//! In-place OCR block overlay and selection replacement overlay flows.

mod color;
mod layout;
mod translate;

use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Manager};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::text::{is_single_word_query, remove_pdf_line_breaks};
use crate::platform::clipboard::write_clipboard;
use crate::platform::ocr::OcrBlock;
use crate::state::AppState;
use crate::window::{query_in_mini, resolve_dark, show_overlay_rect};

use color::{sample_rgb_border_color, sample_subrect_border_color};
use layout::{
    clamp_overlay_rects, count_cjk_and_latin, resolve_overlay_block_langs,
    strip_ui_bullet_ocr_artifacts,
};
use translate::{
    extract_concise_word_meaning, has_translatable_chars, strip_leading_pos_tag,
    translate_fastest_race,
};

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_ocr_blocks_overlay(
    app: &AppHandle,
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
    let st = app.state::<AppState>();
    let seq = st.overlay.seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay.pinned.store(false, Ordering::SeqCst);

    let cfg = st.config_snapshot();
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;

    let (total_cjk, total_latin) = count_cjk_and_latin(&full_original);
    let page_is_mostly_english = total_latin >= 12 && total_latin * 2 >= total_cjk * 3;

    let mut raw_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut orig_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut block_meta: Vec<(usize, String, String, bool, String, usize)> = Vec::new();
    let mut work_items: Vec<(usize, String, String, String, bool, usize)> = Vec::new();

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

        let ox = (b.x as f64 / iw).clamp(0.0, 0.99);
        let oy = (b.y as f64 / ih).clamp(0.0, 0.99);
        let ow = (b.w as f64 / iw).clamp(0.015, 1.0 - ox);
        let oh = (b.h as f64 / ih).clamp(0.012, 1.0 - oy);

        let pad_x = (4.0 / iw).min(0.015);
        let pad_y = (2.5 / ih).min(0.012);
        let nx = (ox - pad_x).clamp(0.0, 0.985);
        let ny = (oy - pad_y).clamp(0.0, 0.985);
        let nw = (ow + pad_x * 2.0).clamp(0.02, 1.0 - nx);
        let nh = (oh + pad_y * 2.0).clamp(0.015, 1.0 - ny);
        let est_lines = b.line_count.max(b.text.lines().count()).max(1);

        orig_rects.push((ox, oy, ow, oh));
        raw_rects.push((nx, ny, nw, nh));
        block_meta.push((idx, bg, fg, dark, cleaned.clone(), est_lines));
        work_items.push((idx, cleaned, from_lang.to_string(), target, dark, est_lines));
    }

    clamp_overlay_rects(&mut raw_rects, &orig_rects);

    let styled_blocks: Vec<serde_json::Value> = block_meta
        .into_iter()
        .zip(raw_rects)
        .map(|((idx, bg, fg, dark, original, est_lines), (nx, ny, nw, nh))| {
            serde_json::json!({
                "idx": idx,
                "x": nx,
                "y": ny,
                "w": nw,
                "h": nh,
                "lines": est_lines,
                "bg": bg,
                "fg": fg,
                "dark": dark,
                "original": original,
                "text": "",
                "loading": true,
            })
        })
        .collect();

    if work_items.is_empty() {
        query_in_mini(app, &full_original);
        return;
    }

    let overall_dark = work_items.first().map(|w| w.4).unwrap_or(false);
    let layout = show_overlay_rect(app, rx, ry, rw, rh);
    crate::window::emit_overlay_state(
        app,
        serde_json::json!({
            "state": "blocks",
            "seq": seq,
            "dark": overall_dark,
            "original": full_original,
            "content": {
                "x": layout.content_x,
                "y": layout.content_y,
                "w": layout.content_w,
                "h": layout.content_h,
            },
            "tools_pos": layout.tools_pos,
            "blocks": styled_blocks,
        }),
    );

    type BatchGroup = (String, String, Vec<(usize, String)>);
    let mut batches: Vec<BatchGroup> = Vec::new();
    for (idx, text, from_lang, target, _, est_lines) in work_items {
        let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let is_short_single = est_lines <= 1 && single_line.chars().count() <= 100;
        let need_new = if !is_short_single {
            true
        } else {
            match batches.last() {
                None => true,
                Some((last_from, last_tgt, items)) => {
                    *last_from != from_lang
                        || *last_tgt != target
                        || items.len() >= 8
                        || items.first().map(|(_, s)| s.chars().count() > 100).unwrap_or(false)
                        || items.iter().map(|(_, s)| s.chars().count() + 1).sum::<usize>()
                            + single_line.chars().count()
                            > 900
                }
            }
        };
        if need_new {
            batches.push((from_lang, target, vec![(idx, single_line)]));
        } else if let Some((_, _, items)) = batches.last_mut() {
            items.push((idx, single_line));
        }
    }

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(4));
    let mut futs = Vec::with_capacity(batches.len());
    for (from_lang, target, items) in batches {
        let app_c = app.clone();
        let eng = st.engine.clone();
        let c = cfg.clone();
        let sem_c = sem.clone();
        futs.push(async move {
            let mut results: Vec<(usize, String)> = Vec::with_capacity(items.len());
            if items.len() == 1 {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                let (idx, text) = items.into_iter().next().unwrap();
                let (translated, err) =
                    translate_fastest_race(eng, c, seq, text, from_lang, target).await;
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                crate::window::emit_overlay_block_update(
                    &app_c,
                    serde_json::json!({
                        "seq": seq,
                        "idx": idx,
                        "text": translated,
                        "error": err,
                    }),
                );
                if err.is_none() {
                    results.push((idx, translated));
                }
                return results;
            }

            let joined = items
                .iter()
                .map(|(_, s)| s.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let batch_res = {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                translate_fastest_race(
                    eng.clone(),
                    c.clone(),
                    seq,
                    joined,
                    from_lang.clone(),
                    target.clone(),
                )
                .await
            };
            if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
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
                    for ((idx, src), line) in items.into_iter().zip(lines) {
                        let (_, has_pos) = strip_leading_pos_tag(line);
                        let line_s = if is_single_word_query(&src) || has_pos {
                            extract_concise_word_meaning(line)
                        } else {
                            line.to_string()
                        };
                        crate::window::emit_overlay_block_update(
                            &app_c,
                            serde_json::json!({
                                "seq": seq,
                                "idx": idx,
                                "text": line_s,
                                "error": serde_json::Value::Null,
                            }),
                        );
                        results.push((idx, line_s));
                    }
                    return results;
                }
            }

            for (idx, text) in items {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    break;
                }
                let (translated, err) = translate_fastest_race(
                    eng.clone(),
                    c.clone(),
                    seq,
                    text,
                    from_lang.clone(),
                    target.clone(),
                )
                .await;
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    break;
                }
                crate::window::emit_overlay_block_update(
                    &app_c,
                    serde_json::json!({
                        "seq": seq,
                        "idx": idx,
                        "text": translated,
                        "error": err,
                    }),
                );
                if err.is_none() {
                    results.push((idx, translated));
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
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
    app: &AppHandle,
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
        query_in_mini(app, &text);
        return;
    };

    let st = app.state::<AppState>();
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
    // Expand sampling region outward by 8px on all sides and filter out OS/browser
    // selection-highlight blue so the overlay matches the true surrounding page background.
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

    let layout = show_overlay_rect(app, rx, ry, rw, rh);
    crate::window::emit_overlay_state(
        app,
        serde_json::json!({
            "state": "blocks",
            "seq": seq,
            "dark": dark,
            "original": cleaned,
            "content": {
                "x": layout.content_x,
                "y": layout.content_y,
                "w": layout.content_w,
                "h": layout.content_h,
            },
            "tools_pos": layout.tools_pos,
            "blocks": [{
                "idx": 0,
                "x": 0.0,
                "y": 0.0,
                "w": 1.0,
                "h": 1.0,
                "bg": bg,
                "fg": fg,
                "dark": dark,
                "original": cleaned,
                "text": "",
                "loading": true,
            }],
        }),
    );

    let detected = detect_language(&cleaned);
    let target = resolve_target_language(detected, "auto");
    let (translated, err) = translate_fastest_race(
        st.engine.clone(),
        cfg.clone(),
        seq,
        cleaned,
        detected.to_string(),
        target,
    )
    .await;
    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }
    if cfg.auto_copy_translation && err.is_none() && !translated.is_empty() {
        let cp = translated.clone();
        drop(tokio::task::spawn_blocking(move || write_clipboard(&cp)));
    }
    crate::window::emit_overlay_block_update(
        app,
        serde_json::json!({
            "seq": seq,
            "idx": 0,
            "text": translated,
            "error": err,
        }),
    );
}

