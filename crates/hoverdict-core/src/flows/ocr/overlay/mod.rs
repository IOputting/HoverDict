//! In-place OCR block overlay and selection replacement overlay flows.

mod color;
mod context;
mod layout;
mod translate;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::text::remove_pdf_line_breaks;
use crate::platform::clipboard::write_clipboard;
use crate::platform::ocr::qr::QrDetection;
use crate::platform::ocr::{toc, OcrBlock};
use crate::services::OverlayCandidate;
use crate::ui_host::{
    resolve_dark, AppContext, OverlayBlockData, OverlayBlockUpdate, OverlayStatePayload, UiEvent,
    WindowId,
};

use color::{compute_safe_clear_margins, sample_block_style, sample_selection_border_color, BlockStyle};
use layout::{
    clamp_expand_bounds_for_regions, clamp_overlay_rects, compute_padded_block_rects,
    count_cjk_and_latin, resolve_overlay_block_langs, strip_ui_bullet_ocr_artifacts,
};
use translate::{
    format_overlay_line, format_translation_text, has_translatable_chars,
    is_non_layout_fatal_error, select_overlay_candidates, translate_fastest_race, Expected,
};
pub use translate::reset_service_stats as reset_overlay_service_stats;

type Work = (usize, String, String, String, usize);

struct UniqueWorkItem {
    indices: Vec<usize>,
    text: String,
    from_lang: String,
    target: String,
    est_lines: usize,
    candidates: Vec<OverlayCandidate>,
}

fn deduplicate_work_items(
    work_items: Vec<(usize, String, String, String, usize)>,
) -> Vec<UniqueWorkItem> {
    let mut out: Vec<UniqueWorkItem> = Vec::new();
    let mut key_to_pos: HashMap<(String, String, String), usize> = HashMap::new();
    for (idx, text, from_lang, target, est_lines) in work_items {
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let key = (normalized.clone(), from_lang.clone(), target.clone());
        if let Some(&pos) = key_to_pos.get(&key) {
            out[pos].indices.push(idx);
            out[pos].est_lines = out[pos].est_lines.max(est_lines);
        } else {
            let pos = out.len();
            key_to_pos.insert(key, pos);
            out.push(UniqueWorkItem {
                indices: vec![idx],
                text: normalized,
                from_lang,
                target,
                est_lines,
                candidates: Vec::new(),
            });
        }
    }
    out
}

struct BatchGroup {
    plan: Option<context::Plan>,
    from_lang: String,
    target: String,
    candidates: Vec<OverlayCandidate>,
    items: Vec<(Vec<usize>, String)>,
}

const MAX_SHORT_ITEM_CHARS: usize = 100;
const MAX_BATCH_ITEMS: usize = 12;
const MAX_BATCH_CHARS: usize = 1400;

fn build_translation_batches(unique_items: Vec<UniqueWorkItem>) -> Vec<BatchGroup> {
    let mut batches: Vec<BatchGroup> = Vec::new();
    let mut open_short_by_group: HashMap<(String, String, Vec<OverlayCandidate>), (usize, usize)> =
        HashMap::new();
    for item in unique_items {
        let item_chars = item.text.chars().count();
        let has_marker_braces = item.text.contains("{{") || item.text.contains("}}");
        let is_short_single =
            item.est_lines <= 1 && item_chars <= MAX_SHORT_ITEM_CHARS && !has_marker_braces;
        if !is_short_single {
            batches.push(BatchGroup {
                plan: None,
                from_lang: item.from_lang,
                target: item.target,
                candidates: item.candidates,
                items: vec![(item.indices, item.text)],
            });
            continue;
        }
        let group_key = (
            item.from_lang.clone(),
            item.target.clone(),
            item.candidates.clone(),
        );
        if let Some(&mut (batch_idx, ref mut total_chars)) =
            open_short_by_group.get_mut(&group_key)
        {
            if batches[batch_idx].items.len() < MAX_BATCH_ITEMS
                && *total_chars + 1 + item_chars <= MAX_BATCH_CHARS
            {
                batches[batch_idx].items.push((item.indices, item.text));
                *total_chars += 1 + item_chars;
                continue;
            }
        }
        let batch_idx = batches.len();
        batches.push(BatchGroup {
            plan: None,
            from_lang: item.from_lang,
            target: item.target,
            candidates: item.candidates,
            items: vec![(item.indices, item.text)],
        });
        open_short_by_group.insert(group_key, (batch_idx, item_chars));
    }
    batches
}

/// Detect when a batch translation silently echoed back a multi-word natural-language
/// English heading/phrase verbatim (e.g. `ORDERING GUIDE`, `Evaluation Board`) while
/// exempting single-token part numbers/codes like `AD9361BBCZ-REEL` or `BC-144-7`.
fn is_suspicious_batch_echo(src: &str, translated: &str, from_lang: &str, target: &str) -> bool {
    if !from_lang.eq_ignore_ascii_case("en")
        || !target.to_ascii_lowercase().starts_with("zh")
    {
        return false;
    }
    let s = src.trim();
    let t = translated.trim();
    if !s.eq_ignore_ascii_case(t) {
        return false;
    }
    let alpha_words = s
        .split_whitespace()
        .filter(|w| w.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2)
        .count();
    alpha_words >= 2
}
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_ocr_blocks_overlay(
    ctx: &Arc<AppContext>,
    seq: u64,
    full_original: String,
    blocks: Vec<OcrBlock>,
    qrs: Vec<QrDetection>,
    img_w: u32,
    img_h: u32,
    rgb: image::RgbImage,
    mut leaders: toc::LeaderCache,
    regions: &[crate::platform::ocr::ppocr::formula::Region],
    [rx, ry, rw, rh]: [i32; 4],
) {
    let st = &ctx.state;
    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }

    let cfg = st.config_snapshot();
    let (total_cjk, total_latin) = count_cjk_and_latin(&full_original);
    let page_is_mostly_english = total_latin >= 12 && total_latin * 2 >= total_cjk * 3;
    let auto_remove_line_breaks = cfg.auto_remove_line_breaks;
    let regions_owned = regions.to_vec();

    // Run CPU-intensive pixel color sampling, obstacle-free margin scanning, and adaptive
    // backdrop synthesis on the blocking pool so the 2-thread Tokio runtime stays responsive.
    let st_style = Arc::clone(&ctx.state);
    let Ok(Some((styled_blocks, mut work_items, text_rects, first_dark, truncated_blocks))) =
        tokio::task::spawn_blocking(move || {
            let mut raw_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
            let mut orig_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
            let mut clear_px_list: Vec<[i32; 4]> = Vec::new();
            let mut block_meta: Vec<(usize, BlockStyle, usize, f64, f64)> = Vec::new();
            let mut work_items: Vec<(usize, String, String, String, usize)> = Vec::new();
            let mut text_rects = Vec::new();
            let mut first_dark: Option<bool> = None;
            let mut formula_skipped = 0usize;
            let mut non_translatable_skipped = 0usize;
            let mut truncated_blocks = 0usize;

            for mut b in blocks {
                if st_style.overlay.seq.load(Ordering::SeqCst) != seq {
                    return None;
                }
                // A native OCR line may straddle an inline formula. Keep that line on screen.
                if regions_owned.iter().any(|r| r.intersects(b.x, b.y, b.w, b.h)) {
                    formula_skipped += 1;
                    continue;
                }
                let mut cleaned = if auto_remove_line_breaks && b.text.contains('\n') {
                    remove_pdf_line_breaks(&b.text)
                } else {
                    b.text.trim().to_string()
                };
                let leader = leaders.lookup(&rgb, &b, &regions_owned);
                if let Some(dots) = leader {
                    b.w = (dots.start - b.x).max(1);
                    cleaned = toc::label(&rgb, &mut b, &cleaned).to_string();
                }
                if context::parameter_only(&cleaned) {
                    non_translatable_skipped += 1;
                    continue;
                }
                if b.line_count <= 1 {
                    cleaned = strip_ui_bullet_ocr_artifacts(&cleaned);
                }
                if !has_translatable_chars(&cleaned) || context::parameter_only(&cleaned) {
                    non_translatable_skipped += 1;
                    continue;
                }
                let Some((from_lang, target)) =
                    resolve_overlay_block_langs(&cleaned, page_is_mostly_english)
                else {
                    non_translatable_skipped += 1;
                    continue;
                };
                if work_items.len() >= 140 {
                    truncated_blocks += 1;
                    continue;
                }
                let idx = work_items.len();
                let est_lines = b.line_count.max(b.text.lines().count()).max(1);
                let avg_lh_px = if b.avg_line_h > 0 {
                    b.avg_line_h as f64
                } else {
                    (b.h.max(1) as f64) / (est_lines as f64)
                };
                let style = sample_block_style(&rgb, b.x, b.y, b.w, b.h, avg_lh_px);
                let mut clear_px = compute_safe_clear_margins(&rgb, b.x, b.y, b.w, b.h, 160, 48);
                if let Some(dots) = leader {
                    clear_px = [0, clear_px[1], (dots.end - b.x - b.w).max(0), clear_px[3]];
                }
                if first_dark.is_none() {
                    first_dark = Some(style.dark);
                }

                let line_h_norm = avg_lh_px / img_h.max(1) as f64;
                let (orig_r, pad_r) = compute_padded_block_rects(
                    b.x, b.y, b.w, b.h, est_lines, img_w, img_h, clear_px,
                );

                orig_rects.push(orig_r);
                // Padding is at most 4 px and already bounded by clear_px; near a formula use only ink rect.
                let near_formula = regions_owned
                    .iter()
                    .any(|r| r.intersects(b.x - 4, b.y - 4, b.w + 8, b.h + 8));
                raw_rects.push(if near_formula { orig_r } else { pad_r });
                clear_px_list.push(clear_px);
                block_meta.push((idx, style, est_lines, line_h_norm, avg_lh_px));
                text_rects.push([b.x, b.y, b.w, b.h]);
                work_items.push((idx, cleaned, from_lang.to_string(), target, est_lines));
            }

            if formula_skipped > 0 || non_translatable_skipped > 0 || truncated_blocks > 0 {
                crate::core::log::info(
                    "overlay",
                    &format!(
                        "seq={seq} submitted={} truncated={truncated_blocks} formula_skipped={formula_skipped} non_translatable={non_translatable_skipped}",
                        work_items.len()
                    ),
                );
            }

            if work_items.is_empty() && qrs.is_empty() {
                return Some((Vec::new(), work_items, text_rects, first_dark, truncated_blocks));
            }

            clamp_overlay_rects(&mut raw_rects, &orig_rects);

            // Compact away overlap-suppressed 0x0 blocks before assigning final indices,
            // building styled blocks, or submitting translation work items so hidden
            // duplicate boxes are neither translated nor included in copy-all/auto-copy.
            if raw_rects.iter().any(|r| r.2 <= 1e-4 || r.3 <= 1e-4) {
                let keep: Vec<bool> = raw_rects
                    .iter()
                    .map(|r| r.2 > 1e-4 && r.3 > 1e-4)
                    .collect();
                let mut k_idx = 0usize;
                raw_rects.retain(|_| {
                    let ok = keep[k_idx];
                    k_idx += 1;
                    ok
                });
                k_idx = 0;
                orig_rects.retain(|_| {
                    let ok = keep[k_idx];
                    k_idx += 1;
                    ok
                });
                k_idx = 0;
                clear_px_list.retain(|_| {
                    let ok = keep[k_idx];
                    k_idx += 1;
                    ok
                });
                k_idx = 0;
                block_meta.retain(|_| {
                    let ok = keep[k_idx];
                    k_idx += 1;
                    ok
                });
                k_idx = 0;
                text_rects.retain(|_| {
                    let ok = keep[k_idx];
                    k_idx += 1;
                    ok
                });
                k_idx = 0;
                work_items.retain(|_| {
                    let ok = keep[k_idx];
                    k_idx += 1;
                    ok
                });
                for (new_idx, meta) in block_meta.iter_mut().enumerate() {
                    meta.0 = new_idx;
                }
                for (new_idx, item) in work_items.iter_mut().enumerate() {
                    item.0 = new_idx;
                }
                if work_items.is_empty() && qrs.is_empty() {
                    return Some((Vec::new(), work_items, text_rects, first_dark, truncated_blocks));
                }
            }
            if st_style.overlay.seq.load(Ordering::SeqCst) != seq {
                return None;
            }

            // Build ready-to-render QR link overlay blocks before dropping `rgb`.
            let iw = img_w.max(1) as f64;
            let ih = img_h.max(1) as f64;
            let mut qr_blocks: Vec<OverlayBlockData> = Vec::with_capacity(qrs.len());
            for (qi, q) in qrs.into_iter().enumerate() {
                let style = sample_block_style(&rgb, q.x, q.y, q.w, q.h, 16.0);
                if first_dark.is_none() {
                    first_dark = Some(style.dark);
                }
                let nx = (q.x as f64 / iw).clamp(0.0, 1.0);
                let ny = (q.y as f64 / ih).clamp(0.0, 1.0);
                let nw = (q.w as f64 / iw).clamp(0.0, (1.0 - nx).max(0.0));
                let nh = (q.h as f64 / ih).clamp(0.0, (1.0 - ny).max(0.0));
                qr_blocks.push(OverlayBlockData {
                    idx: work_items.len() + qi,
                    x: nx,
                    y: ny,
                    w: nw,
                    h: nh,
                    safe_expand: [0.0; 4],
                    lines: 1,
                    line_h_norm: 0.0,
                    bg: style.bg,
                    fg: style.fg,
                    dark: style.dark,
                    bold: false,
                    backdrop: None,
                    text: q.content,
                    loading: false,
                    is_qr: true,
                    link_url: q.url,
                });
            }

            drop(rgb);
            drop(leaders);

            // Compute normalized safe expansion margins relative to each clamped padded rect,
            // further bounded by midpoints to any neighboring block so translations never collide.
            let safe_expands: Vec<[f64; 4]> = (0..raw_rects.len())
                .map(|i| {
                    let (rx_n, ry_n, rw_n, rh_n) = raw_rects[i];
                    if rw_n <= 1e-4 || rh_n <= 1e-4 {
                        return [0.0; 4];
                    }
                    let (ox_n, oy_n, ow_n, oh_n) = orig_rects[i];
                    let [cl, ct, cr, cb] = clear_px_list[i];
                    // Safe outer boundaries from original ink box + obstacle-free background scan
                    let raw_min_x = (ox_n - cl as f64 / iw).max(0.0);
                    let raw_min_y = (oy_n - ct as f64 / ih).max(0.0);
                    let raw_max_x = (ox_n + ow_n + cr as f64 / iw).min(1.0);
                    let raw_max_y = (oy_n + oh_n + cb as f64 / ih).min(1.0);
                    let Some((mut min_x, mut min_y, mut max_x, mut max_y)) =
                        clamp_expand_bounds_for_regions(
                            (rx_n, ry_n, rw_n, rh_n),
                            raw_min_x,
                            raw_min_y,
                            raw_max_x,
                            raw_max_y,
                            &regions_owned,
                            iw,
                            ih,
                        )
                    else {
                        return [0.0; 4];
                    };
                    let gap_x = 2.0 / iw;
                    let gap_y = 2.0 / ih;
                    for (j, &(bx, by, bw, bh)) in raw_rects.iter().enumerate() {
                        if i == j || bw <= 1e-4 || bh <= 1e-4 {
                            continue;
                        }
                        let y_ov = (ry_n + rh_n).min(by + bh) > ry_n.max(by) - gap_y;
                        if y_ov {
                            if bx + bw <= rx_n {
                                let mid = ((bx + bw + rx_n) * 0.5 + gap_x).min(rx_n);
                                min_x = min_x.max(mid);
                            } else if bx >= rx_n + rw_n {
                                let mid = ((rx_n + rw_n + bx) * 0.5 - gap_x).max(rx_n + rw_n);
                                max_x = max_x.min(mid);
                            }
                        }
                        // Limit vertical growth only when the two possible horizontal
                        // footprints can meet. A distant diagram cannot block this column.
                        let (jx, _, jw, _) = orig_rects[j];
                        let [jl, _, jr, _] = clear_px_list[j];
                        let x_ov = max_x
                            .max(rx_n + rw_n)
                            .min((jx + jw + jr as f64 / iw).max(bx + bw))
                            > min_x.min(rx_n).max((jx - jl as f64 / iw).min(bx)) - gap_x;
                        if x_ov {
                            if by + bh <= ry_n {
                                let mid = ((by + bh + ry_n) * 0.5 + gap_y).min(ry_n);
                                min_y = min_y.max(mid);
                            } else if by >= ry_n + rh_n {
                                let mid = ((ry_n + rh_n + by) * 0.5 - gap_y).max(ry_n + rh_n);
                                max_y = max_y.min(mid);
                            }
                        }
                    }
                    [
                        (rx_n - min_x).max(0.0),
                        (ry_n - min_y).max(0.0),
                        (max_x - (rx_n + rw_n)).max(0.0),
                        (max_y - (ry_n + rh_n)).max(0.0),
                    ]
                })
                .collect();

            let styled_blocks: Vec<OverlayBlockData> = block_meta
                .into_iter()
                .zip(raw_rects)
                .zip(safe_expands)
                .map(
                    |(
                        ((idx, style, est_lines, line_h_norm, _), (nx, ny, nw, nh)),
                        safe_expand,
                    )| OverlayBlockData {
                        idx,
                        x: nx,
                        y: ny,
                        w: nw,
                        h: nh,
                        safe_expand,
                        lines: est_lines,
                        line_h_norm,
                        bg: style.bg,
                        fg: style.fg,
                        dark: style.dark,
                        bold: style.bold,
                        backdrop: None,
                        text: String::new(),
                        loading: true,
                        is_qr: false,
                        link_url: None,
                    },
                )
                .chain(qr_blocks)
                .collect();

            Some((
                styled_blocks,
                work_items,
                text_rects,
                first_dark,
                truncated_blocks,
            ))
        })
        .await
    else {
        return;
    };

    if styled_blocks.is_empty() {
        if st.overlay.seq.load(Ordering::SeqCst) == seq {
            ctx.destroy_window(WindowId::Overlay);
        }
        if regions.is_empty() {
            ctx.ui.emit(UiEvent::ShowToast {
                message: "未检测到可翻译文字".into(),
                active: false,
            });
        } else {
            ctx.ui.emit(UiEvent::ShowToast {
                message: "已保留公式，未找到可安全覆盖的正文".into(),
                active: false,
            });
        }
        return;
    }

    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }

    let overall_dark = first_dark.unwrap_or(false);
    let pinned = st.overlay.pinned.load(Ordering::SeqCst);
    let layout = ctx.ui.show_overlay_rect(rx, ry, rw, rh);
    ctx.emit_overlay_state(OverlayStatePayload {
        seq,
        dark: overall_dark,
        original: full_original,
        status_text: String::new(),
        content_x: layout.content_x,
        content_y: layout.content_y,
        content_w: layout.content_w,
        content_h: layout.content_h,
        tools_pos: layout.tools_pos,
        is_selection: false,
        pinned,
        truncated_blocks,
        blocks: styled_blocks,
    });

    if work_items.is_empty() {
        return;
    }

    // Deduplicate identical (text, from_lang, target) blocks within the same overlay page
    // so repeated labels/headers are translated once and fanned out to every matching block.
    // Form contextual requests before fragment-level deduplication or cache
    // lookup. Identical words may mean different things in different formulas.
    // Count original indices before cache lookup, grouping and deduplication.
    let expected_blocks = work_items.len();
    let mut contextual = context::prepare(&mut work_items, &text_rects, regions, &cfg);
    let unique_items = deduplicate_work_items(work_items);

    // Resolve per-item cache hits BEFORE batching so already-translated blocks render in 0ms
    // and never force an entire batch to miss cache when only one line changed.
    let mut cached_done: Vec<(usize, String)> = Vec::new();
    let mut uncached_items: Vec<UniqueWorkItem> = Vec::with_capacity(unique_items.len());
    for mut item in unique_items {
        let candidates = select_overlay_candidates(&cfg, &item.text);
        let cand_ids: Vec<String> = candidates.iter().map(|c| c.service_id.clone()).collect();
        if let Some(hit) = st.engine.lookup_cached_any(
            &cand_ids,
            &cfg,
            &item.text,
            &item.from_lang,
            &item.target,
        ) {
            if let Some(formatted) = format_translation_text(&item.text, &hit) {
                for idx in item.indices {
                    ctx.emit_overlay_block_update(OverlayBlockUpdate {
                        seq,
                        idx,
                        text: formatted.clone(),
                        error: None,
                    });
                    cached_done.push((idx, formatted.clone()));
                }
                continue;
            }
        }
        item.candidates = candidates;
        uncached_items.push(item);
    }

    let mut batches = build_translation_batches(uncached_items);
    batches.append(&mut contextual);

    let has_slow_provider = batches.iter().any(|b| {
        b.candidates
            .iter()
            .any(|c| crate::services::should_avoid_speculative_hedge(&c.service_id, &cfg))
    });
    let page_deadline = tokio::time::Instant::now()
        + if has_slow_provider {
            Duration::from_secs(45)
        } else {
            Duration::from_secs(28)
        };

    let sem = Arc::new(tokio::sync::Semaphore::new(6));
    let http_sem = Arc::new(tokio::sync::Semaphore::new(8));
    let mut futs = Vec::with_capacity(batches.len());
    for batch in batches {
        let from_lang = batch.from_lang;
        let target = batch.target;
        let batch_candidates = batch.candidates;
        let items = batch.items;
        let plan = batch.plan;
        let ctx_c = Arc::clone(ctx);
        let eng = st.engine.clone();
        let c = cfg.clone();
        let sem_c = sem.clone();
        let http_sem_c = http_sem.clone();
        futs.push(async move {
            let mut results: Vec<(usize, String)> = Vec::new();
            if plan.is_none() && items.len() == 1 {
                let Ok(Ok(_permit)) =
                    tokio::time::timeout_at(page_deadline, sem_c.acquire()).await
                else {
                    if ctx_c.state.overlay.seq.load(Ordering::SeqCst) == seq {
                        for (indices, _) in items {
                            for idx in indices {
                                ctx_c.emit_overlay_block_update(OverlayBlockUpdate {
                                    seq,
                                    idx,
                                    text: String::new(),
                                    error: Some("翻译超时".into()),
                                });
                            }
                        }
                    }
                    return results;
                };
                if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                let (indices, text) = items.into_iter().next().unwrap();
                let outcome = translate_fastest_race(
                    Arc::clone(&ctx_c.state),
                    c,
                    http_sem_c,
                    seq,
                    text,
                    from_lang,
                    target,
                    Expected::Text,
                    Some(batch_candidates),
                    page_deadline,
                )
                .await;
                if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                for idx in indices {
                    ctx_c.emit_overlay_block_update(OverlayBlockUpdate {
                        seq,
                        idx,
                        text: outcome.text.clone(),
                        error: outcome.error.clone(),
                    });
                    if outcome.error.is_none() {
                        results.push((idx, outcome.text.clone()));
                    }
                }
                return results;
            }

            let expected_lines = items.len();
            let joined = match &plan {
                Some(p) => p.query.clone(),
                None => {
                    let refs: Vec<&str> = items.iter().map(|(_, s)| s.as_str()).collect();
                    context::encode_tagged_batch(&refs)
                }
            };
            let batch_res = {
                let Ok(Ok(_permit)) =
                    tokio::time::timeout_at(page_deadline, sem_c.acquire()).await
                else {
                    if ctx_c.state.overlay.seq.load(Ordering::SeqCst) == seq {
                        for (indices, _) in items {
                            for idx in indices {
                                ctx_c.emit_overlay_block_update(OverlayBlockUpdate {
                                    seq,
                                    idx,
                                    text: String::new(),
                                    error: Some("翻译超时".into()),
                                });
                            }
                        }
                    }
                    return results;
                };
                if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                translate_fastest_race(
                    Arc::clone(&ctx_c.state),
                    c.clone(),
                    http_sem_c.clone(),
                    seq,
                    joined,
                    from_lang.clone(),
                    target.clone(),
                    plan.as_ref().map_or(Expected::Batch(expected_lines), Expected::Context),
                    Some(batch_candidates.clone()),
                    page_deadline,
                )
                .await
            };
            if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                return results;
            }

            // A lone protected item, or a batch that failed due to auth/offline/rate-limit/budget
            // exhaustion across all candidates, must not fan out into N redundant failing calls.
            let fatal_batch_err = batch_res
                .error
                .as_deref()
                .is_some_and(is_non_layout_fatal_error);
            if (plan.is_some() && items.len() == 1 && batch_res.error.is_some()) || fatal_batch_err {
                for (indices, _) in &items {
                    for idx in indices {
                        ctx_c.emit_overlay_block_update(OverlayBlockUpdate {
                            seq,
                            idx: *idx,
                            text: String::new(),
                            error: batch_res.error.clone(),
                        });
                    }
                }
                return results;
            }

            let mut pending = items;
            if batch_res.error.is_none() {
                let decoded = if let Some(p) = &plan {
                    p.restore(&batch_res.text)
                } else {
                    context::decode_tagged_batch(&batch_res.text, pending.len())
                };
                if let Some(lines) = decoded.filter(|v| v.len() == pending.len()) {
                    let mut retry_items: Vec<(Vec<usize>, String)> = Vec::new();
                    for ((indices, src), line) in pending.into_iter().zip(lines) {
                        let line_s = format_overlay_line(&src, &line);
                        if is_suspicious_batch_echo(&src, &line_s, &from_lang, &target) {
                            retry_items.push((indices, src));
                            continue;
                        }
                        if let Some(winner_sid) = batch_res.service_id.as_ref().filter(|_| plan.is_none()) {
                            eng.cache_translation_text(
                                winner_sid, &c, &src, &from_lang, &target, &line,
                            );
                        }
                        for idx in indices {
                            ctx_c.emit_overlay_block_update(OverlayBlockUpdate {
                                seq,
                                idx,
                                text: line_s.clone(),
                                error: None,
                            });
                            results.push((idx, line_s.clone()));
                        }
                    }
                    pending = retry_items;
                }
            }

            // Bounded concurrent fallback (shares the outer semaphore; no trailing sleep)
            let fallback_futs = pending.into_iter().map(|(indices, text)| {
                let ctx_i = Arc::clone(&ctx_c);
                let c_i = c.clone();
                let sem_i = sem_c.clone();
                let http_sem_i = http_sem_c.clone();
                let cands_i = batch_candidates.clone();
                let fl = from_lang.clone();
                let tg = target.clone();
                async move {
                    let mut item_res = Vec::new();
                    let Ok(Ok(_permit)) =
                        tokio::time::timeout_at(page_deadline, sem_i.acquire()).await
                    else {
                        if ctx_i.state.overlay.seq.load(Ordering::SeqCst) == seq {
                            for idx in indices {
                                ctx_i.emit_overlay_block_update(OverlayBlockUpdate {
                                    seq,
                                    idx,
                                    text: String::new(),
                                    error: Some("翻译超时".into()),
                                });
                            }
                        }
                        return item_res;
                    };
                    if ctx_i.state.overlay.seq.load(Ordering::SeqCst) != seq {
                        return item_res;
                    }
                    let literal = context::Plan::for_text(&text);
                    let query = literal.as_ref().map_or(text, |p| p.query.clone());
                    let mut outcome = translate_fastest_race(
                        Arc::clone(&ctx_i.state),
                        c_i,
                        http_sem_i,
                        seq,
                        query,
                        fl,
                        tg,
                        literal.as_ref().map_or(Expected::Text, Expected::Context),
                        Some(cands_i),
                        page_deadline,
                    )
                    .await;
                    if ctx_i.state.overlay.seq.load(Ordering::SeqCst) != seq {
                        return item_res;
                    }
                    if let Some(p) = literal.filter(|_| outcome.error.is_none()) {
                        match p.restore(&outcome.text) {
                            Some(parts) => outcome.text = parts.join(""),
                            None => {
                                outcome.text.clear();
                                outcome.error = Some("译文占位符不匹配".into());
                            }
                        }
                    }
                    for idx in indices {
                        ctx_i.emit_overlay_block_update(OverlayBlockUpdate {
                            seq,
                            idx,
                            text: outcome.text.clone(),
                            error: outcome.error.clone(),
                        });
                        if outcome.error.is_none() {
                            item_res.push((idx, outcome.text.clone()));
                        }
                    }
                    item_res
                }
            });
            results.extend(
                futures_util::future::join_all(fallback_futs)
                    .await
                    .into_iter()
                    .flatten(),
            );
            results
        });
    }
    let mut done: Vec<(usize, String)> = futures_util::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect();
    done.extend(cached_done);
    if cfg.auto_copy_translation && st.overlay.seq.load(Ordering::SeqCst) == seq {
        match complete_page(done, expected_blocks, truncated_blocks) {
            Some(text) => copy_if_current(ctx, seq, text),
            None => ctx.ui.emit(UiEvent::ShowToast {
                message: "译文不完整，已跳过自动复制".into(),
                active: false,
            }),
        }
    }
}

// Formulae and intentional skips have no work index. Each submitted block,
// including a repeated label, must produce exactly one non-empty translation.
fn complete_page(mut done: Vec<(usize, String)>, expected: usize, truncated: usize) -> Option<String> {
    if truncated != 0 || expected == 0 || done.len() != expected { return None }
    done.sort_unstable_by_key(|(idx, _)| *idx);
    if done.iter().enumerate().any(|(i, (idx, txt))| i != *idx || txt.trim().is_empty()) {
        return None;
    }
    Some(done.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join("\n"))
}

fn copy_if_current(ctx: &Arc<AppContext>, seq: u64, text: String) {
    let ctx = Arc::clone(ctx);
    drop(tokio::task::spawn_blocking(move || {
        if ctx.state.overlay.seq.load(Ordering::SeqCst) == seq && !write_clipboard(&text) {
            ctx.ui.emit(UiEvent::ShowToast {
                message: "复制失败，请手动重试".into(),
                active: false,
            });
        }
    }));
}

/// Show an in-place background-matched translation overlay directly over the selected text.
pub async fn show_selection_overlay(
    ctx: &Arc<AppContext>,
    text: String,
    rect_opt: Option<[i32; 4]>,
) {
    let cursor = tokio::task::spawn_blocking(crate::platform::cursor::probe_exact_cursor)
        .await
        .ok()
        .flatten();
    let (rx, ry, rw, rh, sw, sh) = if let Some([x, y, w, h]) = rect_opt {
        let (sw, sh) = cursor.map(|(_, _, sw, sh)| (sw, sh)).unwrap_or((1920, 1080));
        (x, y, w.clamp(48, 1200), h.clamp(24, 760), sw, sh)
    } else if let Some((cx, cy, sw, sh)) = cursor {
        let [mut ex, mut ey, ew, eh] = super::super::selection::estimate_selection_rect(cx, cy, &text);
        if let Some(mon) = crate::geometry::monitor_rect_at(ctx.ui.as_ref(), cx, cy) {
            let (clamped_x, clamped_y) =
                crate::geometry::clamp_rect_to_work_area(mon, ex, ey, ew, eh, 8);
            ex = clamped_x;
            ey = clamped_y;
        }
        (ex, ey, ew, eh, sw, sh)
    } else {
        ctx.query_in_mini(&text);
        return;
    };

    let st = &ctx.state;
    let seq = st.overlay.seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay.pinned.store(false, Ordering::SeqCst);
    let cfg = st.config_snapshot();

    let fallback_colors = || {
        if resolve_dark(&cfg) {
            ("#1a1e28".to_string(), "#f1f5f9".to_string(), true)
        } else {
            ("#ffffff".to_string(), "#0f172a".to_string(), false)
        }
    };
    let (bg, fg, dark) = if !st.capturer.needs_wayland_auth() {
        let pad = 8i32;
        if let Some((crop, _, _, _, _)) = st
            .capturer
            .capture_region(
                rx - pad,
                ry - pad,
                (rw + pad * 2).min(360),
                (rh + pad * 2).min(180),
                sw,
                sh,
            )
            .await
        {
            sample_selection_border_color(&crop)
        } else {
            fallback_colors()
        }
    } else {
        fallback_colors()
    };

    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }

    let raw_trimmed = text.trim();
    let truncated = raw_trimmed.chars().nth(crate::state::MAX_SELECTION_CHARS).is_some();
    let bounded = if truncated {
        crate::core::text::truncate_chars(raw_trimmed, crate::state::MAX_SELECTION_CHARS)
    } else {
        raw_trimmed.to_string()
    };
    let cleaned = if cfg.auto_remove_line_breaks && bounded.contains('\n') {
        remove_pdf_line_breaks(&bounded)
    } else {
        bounded
    };
    let status_text = if truncated {
        format!("原文超过 {} 字，仅翻译前 {} 字", crate::state::MAX_SELECTION_CHARS, crate::state::MAX_SELECTION_CHARS)
    } else {
        String::new()
    };
    let raw_for_mini = crate::core::text::truncate_chars(raw_trimmed, crate::state::MAX_RAW_SELECTION_CHARS);

    let dpi_scale = crate::geometry::platform_coord_scale(
        crate::geometry::monitor_scale_at(ctx.ui.as_ref(), rx + rw / 2, ry + rh / 2)
    ).max(0.5);
    let est_lines = cleaned
        .lines()
        .count()
        .max(((rh as f64) / (22.0 * dpi_scale)).round() as usize)
        .max(1);
    let layout = ctx.ui.show_overlay_rect(rx, ry, rw, rh);
    ctx.emit_overlay_state(OverlayStatePayload {
        seq,
        dark,
        original: raw_for_mini,
        status_text,
        content_x: layout.content_x,
        content_y: layout.content_y,
        content_w: layout.content_w,
        content_h: layout.content_h,
        tools_pos: layout.tools_pos,
        is_selection: true,
        pinned: false,
        truncated_blocks: 0,
        blocks: vec![OverlayBlockData {
            idx: 0,
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            safe_expand: [0.0; 4],
            lines: est_lines,
            line_h_norm: 0.0,
            bg,
            fg,
            dark,
            bold: false,
            backdrop: None,
            text: String::new(),
            loading: true,
            is_qr: false,
            link_url: None,
        }],
    });

    let detected = detect_language(&cleaned);
    let target = resolve_target_language(detected, "auto");
    let http_sem = Arc::new(tokio::sync::Semaphore::new(4));
    let sel_cands = select_overlay_candidates(&cfg, &cleaned);
    let has_slow = sel_cands
        .iter()
        .any(|c| crate::services::should_avoid_speculative_hedge(&c.service_id, &cfg));
    let page_deadline = tokio::time::Instant::now()
        + if has_slow {
            Duration::from_secs(45)
        } else {
            Duration::from_secs(25)
        };
    let outcome = translate_fastest_race(
        Arc::clone(st),
        cfg.clone(),
        http_sem,
        seq,
        cleaned,
        detected.to_string(),
        target,
        Expected::Text,
        Some(sel_cands),
        page_deadline,
    )
    .await;
    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }
    if cfg.auto_copy_translation
        && outcome.error.is_none()
        && !outcome.text.is_empty()
    {
        if truncated {
            ctx.ui.emit(UiEvent::ShowToast {
                message: "译文已被截断，已跳过自动复制".into(),
                active: false,
            });
        } else {
            copy_if_current(ctx, seq, outcome.text.clone());
        }
    }
    ctx.emit_overlay_block_update(OverlayBlockUpdate {
        seq,
        idx: 0,
        text: outcome.text,
        error: outcome.error,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_pages_are_copied_in_order() {
        let page = vec![(2, "a".into()), (0, "a".into()), (1, "b".into())];
        assert_eq!(complete_page(page.clone(), 3, 0).as_deref(), Some("a\nb\na"));
        assert!(complete_page(page.clone(), 3, 1).is_none());
        assert!(complete_page(page[..2].to_vec(), 3, 0).is_none());
        assert!(complete_page(vec![(0, "a".into()), (0, "b".into())], 2, 0).is_none());
        assert!(complete_page(vec![(0, " ".into())], 1, 0).is_none());
    }

    #[test]
    fn deduplicate_work_items_fans_out_indices() {
        let items = vec![
            (0, "Settings".into(), "en".into(), "zh-CN".into(), 1),
            (1, "Save".into(), "en".into(), "zh-CN".into(), 1),
            (2, "Settings".into(), "en".into(), "zh-CN".into(), 1),
            (3, "  Settings  ".into(), "en".into(), "zh-CN".into(), 1),
        ];
        let deduped = deduplicate_work_items(items);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].text, "Settings");
        assert_eq!(deduped[0].indices, vec![0, 2, 3]);
        assert_eq!(deduped[1].text, "Save");
        assert_eq!(deduped[1].indices, vec![1]);
    }

    #[test]
    fn multiline_short_caption_not_merged_with_following_ui_buttons() {
        let mk_cand = |id: &str| OverlayCandidate {
            service_id: id.into(),
            allow_concurrent_race: false,
        };
        let items = vec![
            UniqueWorkItem {
                indices: vec![0],
                text: "Figure 1: Short two-line caption.".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 2,
                candidates: vec![mk_cand("google")],
            },
            UniqueWorkItem {
                indices: vec![1],
                text: "Save".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec![mk_cand("youdao")],
            },
            UniqueWorkItem {
                indices: vec![2],
                text: "Cancel".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec![mk_cand("youdao")],
            },
        ];
        let batches = build_translation_batches(items);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].items.len(), 1);
        assert_eq!(batches[1].items.len(), 2);
    }

    #[test]
    fn short_items_grouped_across_interleaved_multiline_paragraphs() {
        let mk_cand = |id: &str| OverlayCandidate {
            service_id: id.into(),
            allow_concurrent_race: false,
        };
        let items = vec![
            UniqueWorkItem {
                indices: vec![0],
                text: "Overview".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec![mk_cand("youdao")],
            },
            UniqueWorkItem {
                indices: vec![1],
                text: "A multi-line paragraph describing the architecture.".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 3,
                candidates: vec![mk_cand("google")],
            },
            UniqueWorkItem {
                indices: vec![2],
                text: "Settings".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec![mk_cand("youdao")],
            },
            UniqueWorkItem {
                indices: vec![3],
                text: "Open file".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec![mk_cand("google")],
            },
        ];
        let batches = build_translation_batches(items);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].items.len(), 2);
        assert_eq!(batches[0].items[0].1, "Overview");
        assert_eq!(batches[0].items[1].1, "Settings");
        assert_eq!(batches[1].items.len(), 1);
        assert_eq!(batches[2].items.len(), 1);
        assert_eq!(batches[2].items[0].1, "Open file");
    }

    #[test]
    fn suspicious_batch_echo_flags_english_titles_and_exempts_part_numbers() {
        assert!(is_suspicious_batch_echo("ORDERING GUIDE", "ORDERING GUIDE", "en", "zh-CN"));
        assert!(is_suspicious_batch_echo("Evaluation Board", "Evaluation Board", "en", "zh-CN"));
        assert!(!is_suspicious_batch_echo("AD9361BBCZ-REEL", "AD9361BBCZ-REEL", "en", "zh-CN"));
        assert!(!is_suspicious_batch_echo("BC-144-7", "BC-144-7", "en", "zh-CN"));
        assert!(!is_suspicious_batch_echo("Evaluation Board", "评估板", "en", "zh-CN"));
    }
}
