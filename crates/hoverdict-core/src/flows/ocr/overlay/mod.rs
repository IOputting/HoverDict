//! In-place OCR block overlay and selection replacement overlay flows.

mod color;
mod layout;
mod translate;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::text::{is_single_word_query, remove_pdf_line_breaks};
use crate::platform::clipboard::write_clipboard;
use crate::platform::ocr::OcrBlock;
use crate::platform::send_notification;
use crate::ui_host::{
    resolve_dark, AppContext, OverlayBlockData, OverlayBlockUpdate, OverlayStatePayload,
};

use color::{sample_rgb_border_color, sample_subrect_border_color};
use layout::{
    clamp_overlay_rects, compute_padded_block_rects, count_cjk_and_latin,
    resolve_overlay_block_langs, strip_ui_bullet_ocr_artifacts,
};
use translate::{
    extract_concise_word_meaning, has_translatable_chars, strip_leading_pos_tag,
    translate_fastest_race,
};

struct UniqueWorkItem {
    indices: Vec<usize>,
    text: String,
    from_lang: String,
    target: String,
    est_lines: usize,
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
            });
        }
    }
    out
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
    let mut block_meta: Vec<(usize, String, String, bool, String, usize)> = Vec::new();
    let mut work_items: Vec<(usize, String, String, String, usize)> = Vec::new();
    let mut first_dark: Option<bool> = None;

    for b in blocks.iter() {
        if work_items.len() >= 140 {
            break;
        }
        let mut cleaned = if cfg.auto_remove_line_breaks && b.text.contains('\n') {
            remove_pdf_line_breaks(&b.text)
        } else {
            b.text.trim().to_string()
        };
        if b.line_count <= 1 {
            cleaned = strip_ui_bullet_ocr_artifacts(&cleaned);
        }
        if !has_translatable_chars(&cleaned) {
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
        if first_dark.is_none() {
            first_dark = Some(dark);
        }

        let est_lines = b.line_count.max(b.text.lines().count()).max(1);
        let (orig_r, pad_r) =
            compute_padded_block_rects(b.x, b.y, b.w, b.h, est_lines, img_w, img_h);

        orig_rects.push(orig_r);
        raw_rects.push(pad_r);
        block_meta.push((idx, bg, fg, dark, cleaned.clone(), est_lines));
        work_items.push((idx, cleaned, from_lang.to_string(), target, est_lines));
    }

    if work_items.is_empty() {
        send_notification("HoverDict OCR", "未检测到可翻译文字");
        return;
    }

    clamp_overlay_rects(&mut raw_rects, &orig_rects);

    let styled_blocks: Vec<OverlayBlockData> = block_meta
        .into_iter()
        .zip(raw_rects)
        .map(|((idx, bg, fg, dark, original, est_lines), (nx, ny, nw, nh))| OverlayBlockData {
            idx,
            x: nx,
            y: ny,
            w: nw,
            h: nh,
            lines: est_lines,
            bg,
            fg,
            dark,
            original,
            text: String::new(),
            loading: true,
        })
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
        content_x: layout.content_x,
        content_y: layout.content_y,
        content_w: layout.content_w,
        content_h: layout.content_h,
        tools_pos: layout.tools_pos,
        blocks: styled_blocks,
    });

    // Deduplicate identical (text, from_lang, target) blocks within the same overlay page
    // so repeated labels/headers are translated once and fanned out to every matching block.
    let unique_items = deduplicate_work_items(work_items);

    type BatchGroup = (String, String, Vec<(Vec<usize>, String)>);
    let mut batches: Vec<BatchGroup> = Vec::new();
    for item in unique_items {
        let is_short_single = item.est_lines <= 1 && item.text.chars().count() <= 100;
        let need_new = if !is_short_single {
            true
        } else {
            match batches.last() {
                None => true,
                Some((last_from, last_tgt, items)) => {
                    *last_from != item.from_lang
                        || *last_tgt != item.target
                        || items.len() >= 8
                        || items
                            .first()
                            .map(|(_, s)| s.chars().count() > 100)
                            .unwrap_or(false)
                        || items
                            .iter()
                            .map(|(_, s)| s.chars().count() + 1)
                            .sum::<usize>()
                            + item.text.chars().count()
                            > 900
                }
            }
        };
        if need_new {
            batches.push((item.from_lang, item.target, vec![(item.indices, item.text)]));
        } else if let Some((_, _, items)) = batches.last_mut() {
            items.push((item.indices, item.text));
        }
    }

    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    let mut futs = Vec::with_capacity(batches.len());
    for (from_lang, target, items) in batches {
        let ctx_c = Arc::clone(ctx);
        let eng = st.engine.clone();
        let c = cfg.clone();
        let sem_c = sem.clone();
        futs.push(async move {
            let mut results: Vec<(usize, String)> = Vec::new();
            if items.len() == 1 {
                let _permit = sem_c.acquire().await.ok();
                if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                let (indices, text) = items.into_iter().next().unwrap();
                let (translated, err) =
                    translate_fastest_race(eng, c, seq, text, from_lang, target, None).await;
                if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                for idx in indices {
                    ctx_c.emit_overlay_block_update(OverlayBlockUpdate {
                        seq,
                        idx,
                        text: translated.clone(),
                        error: err.clone(),
                    });
                    if err.is_none() {
                        results.push((idx, translated.clone()));
                    }
                }
                return results;
            }

            let expected_lines = items.len();
            let joined = items
                .iter()
                .map(|(_, s)| s.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let batch_res = {
                let _permit = sem_c.acquire().await.ok();
                if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                translate_fastest_race(
                    eng.clone(),
                    c.clone(),
                    seq,
                    joined,
                    from_lang.clone(),
                    target.clone(),
                    Some(expected_lines),
                )
                .await
            };
            if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != seq {
                return results;
            }

            if batch_res.1.is_none() {
                let lines: Vec<&str> = batch_res
                    .0
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                if lines.len() == items.len() {
                    for ((indices, src), line) in items.into_iter().zip(lines) {
                        let (_, has_pos) = strip_leading_pos_tag(line);
                        let line_s = if is_single_word_query(&src) || has_pos {
                            extract_concise_word_meaning(line)
                        } else {
                            line.to_string()
                        };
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
                    return results;
                }
            }

            // Bounded concurrent fallback (shares the outer semaphore; no trailing sleep)
            let fallback_futs = items.into_iter().map(|(indices, text)| {
                let ctx_i = Arc::clone(&ctx_c);
                let eng_i = eng.clone();
                let c_i = c.clone();
                let sem_i = sem_c.clone();
                let fl = from_lang.clone();
                let tg = target.clone();
                async move {
                    let mut item_res = Vec::new();
                    let _permit = sem_i.acquire().await.ok();
                    if ctx_i.state.overlay.seq.load(Ordering::SeqCst) != seq {
                        return item_res;
                    }
                    let (translated, err) =
                        translate_fastest_race(eng_i, c_i, seq, text, fl, tg, None).await;
                    if ctx_i.state.overlay.seq.load(Ordering::SeqCst) != seq {
                        return item_res;
                    }
                    for idx in indices {
                        ctx_i.emit_overlay_block_update(OverlayBlockUpdate {
                            seq,
                            idx,
                            text: translated.clone(),
                            error: err.clone(),
                        });
                        if err.is_none() {
                            item_res.push((idx, translated.clone()));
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
    let done: Vec<(usize, String)> = futures_util::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect();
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

    let cleaned = if cfg.auto_remove_line_breaks && text.contains('\n') {
        remove_pdf_line_breaks(&text)
    } else {
        text.trim().to_string()
    };

    let layout = ctx.ui.show_overlay_rect(rx, ry, rw, rh);
    ctx.emit_overlay_state(OverlayStatePayload {
        seq,
        dark,
        original: cleaned.clone(),
        content_x: layout.content_x,
        content_y: layout.content_y,
        content_w: layout.content_w,
        content_h: layout.content_h,
        tools_pos: layout.tools_pos,
        blocks: vec![OverlayBlockData {
            idx: 0,
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            lines: cleaned.lines().count().max(1),
            bg,
            fg,
            dark,
            original: cleaned.clone(),
            text: String::new(),
            loading: true,
        }],
    });

    let detected = detect_language(&cleaned);
    let target = resolve_target_language(detected, "auto");
    let (translated, err) = translate_fastest_race(
        st.engine.clone(),
        cfg.clone(),
        seq,
        cleaned,
        detected.to_string(),
        target,
        None,
    )
    .await;
    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }
    if cfg.auto_copy_translation && err.is_none() && !translated.is_empty() {
        let cp = translated.clone();
        drop(tokio::task::spawn_blocking(move || write_clipboard(&cp)));
    }
    ctx.emit_overlay_block_update(OverlayBlockUpdate {
        seq,
        idx: 0,
        text: translated,
        error: err,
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
}
