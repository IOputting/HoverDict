//! In-place OCR block overlay and selection replacement overlay flows.

mod color;
mod context;
mod layout;
mod translate;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::text::remove_pdf_line_breaks;
use crate::platform::clipboard::write_clipboard;
use crate::platform::ocr::{toc, OcrBlock};
use crate::platform::send_notification;
use crate::ui_host::{
    resolve_dark, AppContext, OverlayBlockData, OverlayBlockUpdate, OverlayStatePayload, WindowId,
};

use color::{
    compute_safe_clear_margins, sample_rgb_border_color, sample_subrect_border_color,
};
use layout::{
    clamp_overlay_rects, compute_padded_block_rects, count_cjk_and_latin,
    resolve_overlay_block_langs, strip_ui_bullet_ocr_artifacts,
};
use translate::{
    format_overlay_line, format_translation_text, has_translatable_chars,
    select_overlay_candidates, translate_fastest_race,
};

type Work = (usize, String, String, String, usize);

struct UniqueWorkItem {
    indices: Vec<usize>,
    text: String,
    from_lang: String,
    target: String,
    est_lines: usize,
    candidates: Vec<String>,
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
    candidates: Vec<String>,
    items: Vec<(Vec<usize>, String)>,
}

const MAX_SHORT_ITEM_CHARS: usize = 100;
const MAX_BATCH_ITEMS: usize = 12;
const MAX_BATCH_CHARS: usize = 1400;

fn build_translation_batches(unique_items: Vec<UniqueWorkItem>) -> Vec<BatchGroup> {
    let mut batches: Vec<BatchGroup> = Vec::new();
    let mut open_short_by_group: HashMap<(String, String, Vec<String>), (usize, usize)> =
        HashMap::new();
    for item in unique_items {
        let item_chars = item.text.chars().count();
        let is_short_single = item.est_lines <= 1 && item_chars <= MAX_SHORT_ITEM_CHARS;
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
    img_w: u32,
    img_h: u32,
    rgb_opt: Option<image::RgbImage>,
    regions: &[crate::platform::ocr::ppocr::formula::Region],
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
) {
    let st = &ctx.state;
    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }

    let cfg = st.config_snapshot();
    let (total_cjk, total_latin) = count_cjk_and_latin(&full_original);
    let page_is_mostly_english = total_latin >= 12 && total_latin * 2 >= total_cjk * 3;

    let mut raw_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut orig_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut clear_px_list: Vec<[i32; 4]> = Vec::new();
    let mut block_meta: Vec<(usize, String, String, bool, usize, f64)> = Vec::new();
    let mut work_items: Vec<(usize, String, String, String, usize)> = Vec::new();
    let mut text_rects = Vec::new();
    let mut first_dark: Option<bool> = None;

    for mut b in blocks {
        // A native OCR line may straddle an inline formula. Keep that line on screen.
        if regions.iter().any(|r| r.intersects(b.x, b.y, b.w, b.h)) {
            continue;
        }
        if work_items.len() >= 140 {
            break;
        }
        let mut cleaned = if cfg.auto_remove_line_breaks && b.text.contains('\n') {
            remove_pdf_line_breaks(&b.text)
        } else {
            b.text.trim().to_string()
        };
        let leader = rgb_opt.as_ref().and_then(|rgb| toc::leader(rgb, &b));
        if let (Some(dots), Some(rgb)) = (&leader, &rgb_opt) {
            b.w = (dots.start - b.x).max(1);
            cleaned = toc::label(rgb, &mut b, &cleaned).to_string();
        }
        if b.line_count <= 1 {
            cleaned = strip_ui_bullet_ocr_artifacts(&cleaned);
        }
        if !has_translatable_chars(&cleaned) || context::parameter_only(&cleaned) {
            continue;
        }
        let Some((from_lang, target)) =
            resolve_overlay_block_langs(&cleaned, page_is_mostly_english)
        else {
            continue;
        };
        let idx = work_items.len();
        let (bg, fg, dark) = rgb_opt
            .as_ref()
            .map(|rgb| sample_subrect_border_color(rgb, b.x, b.y, b.w, b.h))
            .unwrap_or_else(|| ("#ffffff".into(), "#0f172a".into(), false));
        let mut clear_px = rgb_opt
            .as_ref()
            .map(|rgb| compute_safe_clear_margins(rgb, b.x, b.y, b.w, b.h, 160, 48))
            .unwrap_or([0; 4]);
        if let Some(dots) = leader {
            clear_px = [0, clear_px[1], (dots.end - b.x - b.w).max(0), clear_px[3]];
        }
        if first_dark.is_none() {
            first_dark = Some(dark);
        }

        let est_lines = b.line_count.max(b.text.lines().count()).max(1);
        let avg_lh_px = if b.avg_line_h > 0 {
            b.avg_line_h as f64
        } else {
            (b.h.max(1) as f64) / (est_lines as f64)
        };
        let line_h_norm = avg_lh_px / img_h.max(1) as f64;
        let (orig_r, pad_r) =
            compute_padded_block_rects(b.x, b.y, b.w, b.h, est_lines, img_w, img_h);

        orig_rects.push(orig_r);
        // Padding is at most 4 px. Near an obstacle use only the ink rectangle.
        let near_formula = regions.iter().any(|r| r.intersects(b.x-4, b.y-4, b.w+8, b.h+8));
        raw_rects.push(if near_formula { orig_r } else { pad_r });
        clear_px_list.push(clear_px);
        block_meta.push((idx, bg, fg, dark, est_lines, line_h_norm));
        text_rects.push([b.x, b.y, b.w, b.h]);
        work_items.push((idx, cleaned, from_lang.to_string(), target, est_lines));
    }

    // Release the full-screen/region RGB buffer immediately after border color & clearance
    // sampling so it is never held across async network translation awaits.
    drop(rgb_opt);

    if work_items.is_empty() {
        if st.overlay.seq.load(Ordering::SeqCst) == seq {
            ctx.destroy_window(WindowId::Overlay);
        }
        if regions.is_empty() {
            send_notification("HoverDict OCR", "未检测到可翻译文字");
        } else {
            send_notification("HoverDict OCR", "已保留公式，未找到可安全覆盖的正文");
        }
        return;
    }

    clamp_overlay_rects(&mut raw_rects, &orig_rects);

    // Compute normalized safe expansion margins relative to each clamped padded rect,
    // further bounded by midpoints to any neighboring block so translations never collide.
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;
    let safe_expands: Vec<[f64; 4]> = (0..raw_rects.len())
        .map(|i| {
            let (rx_n, ry_n, rw_n, rh_n) = raw_rects[i];
            if rw_n <= 1e-4 || rh_n <= 1e-4 {
                return [0.0; 4];
            }
            let (ox_n, oy_n, ow_n, oh_n) = orig_rects[i];
            let [cl, ct, cr, cb] = clear_px_list[i];
            // Safe outer boundaries from original ink box + obstacle-free background scan
            let mut min_x = (ox_n - cl as f64 / iw).max(0.0);
            let mut min_y = (oy_n - ct as f64 / ih).max(0.0);
            let mut max_x = (ox_n + ow_n + cr as f64 / iw).min(1.0);
            let mut max_y = (oy_n + oh_n + cb as f64 / ih).min(1.0);
            for r in regions {
                let left = r.left as f64 / iw;
                let right = r.right as f64 / iw;
                let top = r.top as f64 / ih;
                let bottom = r.bottom as f64 / ih;
                if right <= rx_n {
                    min_x = min_x.max(right);
                } else if left >= rx_n + rw_n {
                    max_x = max_x.min(left);
                } else if bottom <= ry_n {
                    min_y = min_y.max(bottom);
                } else if top >= ry_n + rh_n {
                    max_y = max_y.min(top);
                } else {
                    return [0.0; 4];
                }
            }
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
                let x_ov = max_x.max(rx_n + rw_n).min((jx + jw + jr as f64 / iw).max(bx + bw))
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
            |(((idx, bg, fg, dark, est_lines, line_h_norm), (nx, ny, nw, nh)), safe_expand)| {
                OverlayBlockData {
                    idx,
                    x: nx,
                    y: ny,
                    w: nw,
                    h: nh,
                    safe_expand,
                    lines: est_lines,
                    line_h_norm,
                    bg,
                    fg,
                    dark,
                    text: String::new(),
                    loading: true,
                }
            },
        )
        .collect();

    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }

    let overall_dark = first_dark.unwrap_or(false);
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
        blocks: styled_blocks,
    });

    // Deduplicate identical (text, from_lang, target) blocks within the same overlay page
    // so repeated labels/headers are translated once and fanned out to every matching block.
    // Form contextual requests before fragment-level deduplication or cache
    // lookup. Identical words may mean different things in different formulas.
    let mut contextual = context::prepare(&mut work_items, &text_rects, regions, &cfg);
    let unique_items = deduplicate_work_items(work_items);

    // Resolve per-item cache hits BEFORE batching so already-translated blocks render in 0ms
    // and never force an entire batch to miss cache when only one line changed.
    let mut cached_done: Vec<(usize, String)> = Vec::new();
    let mut uncached_items: Vec<UniqueWorkItem> = Vec::with_capacity(unique_items.len());
    for mut item in unique_items {
        let candidates = select_overlay_candidates(&cfg, &item.text);
        if let Some(hit) = st.engine.lookup_cached_any(
            &candidates,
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
                let _permit = sem_c.acquire().await.ok();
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
                    None,
                    Some(batch_candidates),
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
                None => items.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join("\n"),
            };
            let batch_res = {
                let _permit = sem_c.acquire().await.ok();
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
                    plan.is_none().then_some(expected_lines),
                    Some(batch_candidates.clone()),
                )
                .await
            };
            if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                return results;
            }

            if batch_res.error.is_none() {
                let restored;
                let lines: Vec<&str> = if let Some(p) = &plan {
                    restored = p.restore(&batch_res.text).unwrap_or_default();
                    restored.iter().map(String::as_str).collect()
                } else {
                    batch_res.text.lines().map(str::trim).filter(|l| !l.is_empty()).collect()
                };
                if lines.len() == items.len() {
                    let mut retry_items: Vec<(Vec<usize>, String)> = Vec::new();
                    for ((indices, src), line) in items.into_iter().zip(lines) {
                        let line_s = format_overlay_line(&src, line);
                        if is_suspicious_batch_echo(&src, &line_s, &from_lang, &target) {
                            retry_items.push((indices, src));
                            continue;
                        }
                        if let Some(winner_sid) = batch_res.service_id.as_ref().filter(|_| plan.is_none()) {
                            eng.cache_translation_text(
                                winner_sid, &c, &src, &from_lang, &target, line,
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
                    if !retry_items.is_empty() {
                        let retry_futs = retry_items.into_iter().map(|(indices, text)| {
                            let ctx_i = Arc::clone(&ctx_c);
                            let c_i = c.clone();
                            let sem_i = sem_c.clone();
                            let http_sem_i = http_sem_c.clone();
                            let cands_i = batch_candidates.clone();
                            let fl = from_lang.clone();
                            let tg = target.clone();
                            async move {
                                let mut item_res = Vec::new();
                                let _permit = sem_i.acquire().await.ok();
                                if ctx_i.state.overlay.seq.load(Ordering::SeqCst) != seq {
                                    return item_res;
                                }
                                let outcome = translate_fastest_race(
                                    Arc::clone(&ctx_i.state),
                                    c_i,
                                    http_sem_i,
                                    seq,
                                    text,
                                    fl,
                                    tg,
                                    None,
                                    Some(cands_i),
                                )
                                .await;
                                if ctx_i.state.overlay.seq.load(Ordering::SeqCst) != seq {
                                    return item_res;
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
                            futures_util::future::join_all(retry_futs)
                                .await
                                .into_iter()
                                .flatten(),
                        );
                    }
                    return results;
                }
            }

            // Bounded concurrent fallback (shares the outer semaphore; no trailing sleep)
            let fallback_futs = items.into_iter().map(|(indices, text)| {
                let ctx_i = Arc::clone(&ctx_c);
                let c_i = c.clone();
                let sem_i = sem_c.clone();
                let http_sem_i = http_sem_c.clone();
                let cands_i = batch_candidates.clone();
                let fl = from_lang.clone();
                let tg = target.clone();
                async move {
                    let mut item_res = Vec::new();
                    let _permit = sem_i.acquire().await.ok();
                    if ctx_i.state.overlay.seq.load(Ordering::SeqCst) != seq {
                        return item_res;
                    }
                    let outcome = translate_fastest_race(
                        Arc::clone(&ctx_i.state),
                        c_i,
                        http_sem_i,
                        seq,
                        text,
                        fl,
                        tg,
                        None,
                        Some(cands_i),
                    )
                    .await;
                    if ctx_i.state.overlay.seq.load(Ordering::SeqCst) != seq {
                        return item_res;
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
        let mut sorted = done;
        sorted.sort_by_key(|(idx, _)| *idx);
        let all_txt = sorted
            .into_iter()
            .filter(|(_, t)| !t.is_empty())
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join("\n");
        if !all_txt.is_empty() {
            drop(tokio::task::spawn_blocking(move || write_clipboard(&all_txt)));
        }
    }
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
        let [ex, ey, ew, eh] = super::super::selection::estimate_selection_rect(cx, cy, &text);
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
            sample_rgb_border_color(&crop, true)
        } else {
            fallback_colors()
        }
    } else {
        fallback_colors()
    };

    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }

    let cleaned = if cfg.auto_remove_line_breaks && text.contains('\n') {
        remove_pdf_line_breaks(&text)
    } else {
        text.trim().to_string()
    };

    let dpi_scale = crate::geometry::monitor_scale_at(ctx.ui.as_ref(), rx + rw / 2, ry + rh / 2)
        .max(0.5);
    let est_lines = text
        .lines()
        .count()
        .max(((rh as f64) / (22.0 * dpi_scale)).round() as usize)
        .max(1);
    let layout = ctx.ui.show_overlay_rect(rx, ry, rw, rh);
    ctx.emit_overlay_state(OverlayStatePayload {
        seq,
        dark,
        original: cleaned.clone(),
        status_text: String::new(),
        content_x: layout.content_x,
        content_y: layout.content_y,
        content_w: layout.content_w,
        content_h: layout.content_h,
        tools_pos: layout.tools_pos,
        is_selection: true,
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
            text: String::new(),
            loading: true,
        }],
    });

    let detected = detect_language(&cleaned);
    let target = resolve_target_language(detected, "auto");
    let http_sem = Arc::new(tokio::sync::Semaphore::new(4));
    let outcome = translate_fastest_race(
        Arc::clone(st),
        cfg.clone(),
        http_sem,
        seq,
        cleaned,
        detected.to_string(),
        target,
        None,
        None,
    )
    .await;
    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }
    if cfg.auto_copy_translation && outcome.error.is_none() && !outcome.text.is_empty() {
        let cp = outcome.text.clone();
        drop(tokio::task::spawn_blocking(move || write_clipboard(&cp)));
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
        let items = vec![
            UniqueWorkItem {
                indices: vec![0],
                text: "Figure 1: Short two-line caption.".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 2,
                candidates: vec!["google".into()],
            },
            UniqueWorkItem {
                indices: vec![1],
                text: "Save".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec!["youdao".into()],
            },
            UniqueWorkItem {
                indices: vec![2],
                text: "Cancel".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec!["youdao".into()],
            },
        ];
        let batches = build_translation_batches(items);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].items.len(), 1);
        assert_eq!(batches[1].items.len(), 2);
    }

    #[test]
    fn short_items_grouped_across_interleaved_multiline_paragraphs() {
        let items = vec![
            UniqueWorkItem {
                indices: vec![0],
                text: "Overview".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec!["youdao".into()],
            },
            UniqueWorkItem {
                indices: vec![1],
                text: "A multi-line paragraph describing the architecture.".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 3,
                candidates: vec!["google".into()],
            },
            UniqueWorkItem {
                indices: vec![2],
                text: "Settings".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec!["youdao".into()],
            },
            UniqueWorkItem {
                indices: vec![3],
                text: "Open file".into(),
                from_lang: "en".into(),
                target: "zh-CN".into(),
                est_lines: 1,
                candidates: vec!["google".into()],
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
