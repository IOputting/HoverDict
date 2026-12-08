use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::{is_single_word_query, remove_pdf_line_breaks};
#[cfg(target_os = "linux")]
use crate::core::text::encode_base64;
use crate::platform::clipboard::write_clipboard;
#[cfg(target_os = "linux")]
use crate::platform::cursor::probe_exact_cursor;
#[cfg(target_os = "linux")]
use crate::platform::ocr::CapturedArea;
use crate::platform::ocr::{capture_interactive_area, ocr_image_blocks, ocr_image_file, OcrBlock};
use crate::platform::send_notification;
use crate::state::AppState;
use crate::window::{hide_mini, query_in_mini, resolve_dark, show_overlay_rect};

fn sample_subrect_border_color(
    rgb: &image::RgbImage,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
) -> (String, String, bool) {
    let (iw, ih) = rgb.dimensions();
    if iw == 0 || ih == 0 {
        return ("#ffffff".into(), "#0f172a".into(), false);
    }
    let x0 = (bx - 3).clamp(0, iw as i32 - 1) as u32;
    let y0 = (by - 3).clamp(0, ih as i32 - 1) as u32;
    let x1 = (bx + bw + 3).clamp(x0 as i32 + 1, iw as i32) as u32;
    let y1 = (by + bh + 3).clamp(y0 as i32 + 1, ih as i32) as u32;
    let sub = image::imageops::crop_imm(rgb, x0, y0, x1 - x0, y1 - y0).to_image();
    sample_rgb_border_color(&sub)
}

fn sample_rgb_border_color(rgb: &image::RgbImage) -> (String, String, bool) {
    let fallback = ("#ffffff".to_string(), "#0f172a".to_string(), false);
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return fallback;
    }
    let mut rs: Vec<u8> = Vec::new();
    let mut gs: Vec<u8> = Vec::new();
    let mut bs: Vec<u8> = Vec::new();
    let step_x = (w / 60).max(1);
    let step_y = (h / 40).max(1);
    for y in [0, 1.min(h - 1), h.saturating_sub(2), h - 1] {
        let mut x = 0;
        while x < w {
            let p = rgb.get_pixel(x, y).0;
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
            x += step_x;
        }
    }
    for x in [0, 1.min(w - 1), w.saturating_sub(2), w - 1] {
        let mut y = 0;
        while y < h {
            let p = rgb.get_pixel(x, y).0;
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
            y += step_y;
        }
    }
    if rs.is_empty() {
        return fallback;
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    let r = rs[mid];
    let g = gs[mid];
    let b = bs[mid];
    let lum = (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000;
    let is_dark = lum < 140;
    let bg = format!("#{r:02x}{g:02x}{b:02x}");
    let fg = if is_dark {
        "#f1f5f9".to_string()
    } else {
        "#0f172a".to_string()
    };
    (bg, fg, is_dark)
}
#[cfg(target_os = "linux")]
pub fn destroy_all_snip_windows(app: &AppHandle) {
    let labels: Vec<String> = app
        .webview_windows()
        .keys()
        .filter(|k| k.starts_with("snip"))
        .cloned()
        .collect();
    for lbl in labels {
        if let Some(w) = app.get_webview_window(&lbl) {
            let _ = w.destroy();
        }
    }
}

#[cfg(target_os = "linux")]
async fn capture_via_pipewire_snip(app: &AppHandle) -> Option<Option<CapturedArea>> {
    let st = app.state::<AppState>();
    let (cx, cy, sw, sh) = tokio::task::spawn_blocking(probe_exact_cursor)
        .await
        .ok()
        .flatten()
        .unwrap_or((0, 0, 0, 0));
    let frames = st.capturer.grab_all_frames(sw, sh).await?;
    if frames.is_empty() {
        return None;
    }

    let data_urls: Vec<String> = tokio::task::spawn_blocking({
        let imgs: Vec<image::RgbImage> = frames.iter().map(|(f, _, _, _, _)| f.clone()).collect();
        move || {
            imgs.into_iter()
                .map(|f| {
                    let mut buf = std::io::Cursor::new(Vec::new());
                    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 92);
                    if enc.encode_image(&f).is_ok() {
                        format!("data:image/jpeg;base64,{}", encode_base64(&buf.into_inner()))
                    } else {
                        String::new()
                    }
                })
                .collect()
        }
    })
    .await
    .ok()?;
    if data_urls.iter().all(|u| u.is_empty()) {
        return None;
    }

    let geoms: Vec<(String, i32, i32, i32, i32, bool)> = frames
        .iter()
        .enumerate()
        .map(|(idx, (_, mx, my, mw, mh))| {
            let has_cursor = cx >= *mx && cx < *mx + *mw && cy >= *my && cy < *my + *mh;
            (format!("snip-{idx}"), *mx, *my, *mw, *mh, has_cursor)
        })
        .collect();

    *st.snip_data_urls.lock_safe() = data_urls;
    {
        let mut gmap = st.snip_geoms.lock_safe();
        gmap.clear();
        for (lbl, mx, my, mw, mh, _) in &geoms {
            gmap.insert(lbl.clone(), [*mx, *my, *mw, *mh]);
        }
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    *st.snip_tx.lock_safe() = Some(tx);

    let app_w = app.clone();
    let geoms_c = geoms.clone();
    let _ = app.run_on_main_thread(move || {
        destroy_all_snip_windows(&app_w);
        for (idx, (lbl, mon_x, mon_y, mon_w, mon_h, has_cursor)) in geoms_c.iter().enumerate() {
            let _ = tauri::WebviewWindowBuilder::new(
                &app_w,
                lbl,
                tauri::WebviewUrl::App(format!("index.html#snip-{idx}").into()),
            )
            .title("HoverDict Snip")
            .position(*mon_x as f64, *mon_y as f64)
            .inner_size((*mon_w).max(320) as f64, (*mon_h).max(200) as f64)
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(*has_cursor)
            .visible(false)
            .build();
        }
    });

    let app_fb = app.clone();
    let geoms_fb = geoms.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(280)).await;
        let app_fb2 = app_fb.clone();
        let _ = app_fb.run_on_main_thread(move || {
            for (lbl, mon_x, mon_y, _, _, has_cursor) in &geoms_fb {
                if let Some(w) = app_fb2.get_webview_window(lbl) {
                    if !w.is_visible().unwrap_or(false) {
                        let _ = w.set_position(tauri::PhysicalPosition::new(*mon_x, *mon_y));
                        let _ = w.show();
                        let _ = w.set_fullscreen(true);
                        if *has_cursor {
                            let _ = w.set_focus();
                        }
                    }
                }
            }
        });
    });

    let selection = match tokio::time::timeout(Duration::from_secs(60), rx).await {
        Ok(Ok(r)) => r,
        _ => {
            let app_c = app.clone();
            let _ = app.run_on_main_thread(move || {
                destroy_all_snip_windows(&app_c);
            });
            None
        }
    };
    st.snip_data_urls.lock_safe().clear();
    st.snip_geoms.lock_safe().clear();

    let Some((mon_idx, [x0, y0, x1, y1])) = selection else {
        return Some(None);
    };
    let Some((frame, mx, my, mw, mh)) = frames.into_iter().nth(mon_idx) else {
        return Some(None);
    };
    let fw = frame.width();
    let fh = frame.height();
    let px0 = ((x0.clamp(0.0, 1.0) * fw as f64).round() as u32).min(fw.saturating_sub(1));
    let py0 = ((y0.clamp(0.0, 1.0) * fh as f64).round() as u32).min(fh.saturating_sub(1));
    let px1 = ((x1.clamp(0.0, 1.0) * fw as f64).round() as u32).min(fw);
    let py1 = ((y1.clamp(0.0, 1.0) * fh as f64).round() as u32).min(fh);
    if px1 <= px0 + 6 || py1 <= py0 + 6 {
        return Some(None);
    }
    let rx = mx + (x0.clamp(0.0, 1.0) * mw as f64).round() as i32;
    let ry = my + (y0.clamp(0.0, 1.0) * mh as f64).round() as i32;
    let rw = ((x1.clamp(0.0, 1.0) - x0.clamp(0.0, 1.0)) * mw as f64).round() as i32;
    let rh = ((y1.clamp(0.0, 1.0) - y0.clamp(0.0, 1.0)) * mh as f64).round() as i32;
    let out = std::env::temp_dir().join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
    let out_c = out.clone();
    let ok = tokio::task::spawn_blocking(move || {
        let crop = image::imageops::crop_imm(&frame, px0, py0, px1 - px0, py1 - py0).to_image();
        crop.save(&out_c).is_ok()
    })
    .await
    .unwrap_or(false);
    if ok && out.exists() {
        Some(Some(CapturedArea {
            path: out,
            rect: Some([rx, ry, rw.max(16), rh.max(16)]),
        }))
    } else {
        Some(None)
    }
}

pub fn run_ocr_flow(app: AppHandle, silent: bool) {
    if app
        .state::<AppState>()
        .ocr_capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let (tx_hid, rx_hid) = tokio::sync::oneshot::channel::<bool>();
        let app_hide = app.clone();
        let _ = app.run_on_main_thread(move || {
            let st = app_hide.state::<AppState>();
            let mut hid_any = false;
            for lbl in ["mini", "pop", "hover", "overlay"] {
                if let Some(w) = app_hide.get_webview_window(lbl) {
                    if w.is_visible().unwrap_or(false) {
                        hid_any = true;
                        if lbl == "mini" {
                            hide_mini(&w, &st);
                        } else {
                            let _ = w.hide();
                        }
                    }
                }
            }
            let _ = tx_hid.send(hid_any);
        });
        if rx_hid.await.unwrap_or(false) {
            tokio::time::sleep(Duration::from_millis(160)).await;
        } else {
            #[cfg(target_os = "linux")]
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let path_opt = {
            #[cfg(target_os = "linux")]
            {
                let has_pw = !app.state::<AppState>().capturer.needs_wayland_auth();
                if has_pw {
                    match capture_via_pipewire_snip(&app).await {
                        Some(res) => res,
                        None => capture_interactive_area().await,
                    }
                } else {
                    capture_interactive_area().await
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                capture_interactive_area().await
            }
        };

        let app_clear = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            app_clear
                .state::<AppState>()
                .ocr_capturing
                .store(false, Ordering::SeqCst);
        });

        let Some(captured) = path_opt else {
            return;
        };
        let path = captured.path;
        let rect_opt = captured.rect;
        let use_overlay = !silent
            && rect_opt.is_some()
            && app.state::<AppState>().config.lock_safe().ocr_overlay_replace;

        if use_overlay {
            let parsed = tokio::task::spawn_blocking({
                let p = path.clone();
                move || {
                    let ocr = ocr_image_blocks(&p);
                    let rgb = image::open(&p).ok().map(|i| i.to_rgb8());
                    (ocr, rgb)
                }
            })
            .await
            .unwrap_or_else(|_| (Err("OCR 线程异常".into()), None));

            let _ = std::fs::remove_file(&path);

            match parsed.0 {
                Ok((full_text, blocks, img_w, img_h)) if !blocks.is_empty() => {
                    crate::core::log::info(
                        "ocr",
                        &format!(
                            "interactive overlay blocks={} chars={}",
                            blocks.len(),
                            full_text.chars().count()
                        ),
                    );
                    if let Some([rx, ry, rw, rh]) = rect_opt {
                        run_ocr_blocks_overlay(
                            &app,
                            full_text,
                            blocks,
                            img_w,
                            img_h,
                            parsed.1,
                            rx,
                            ry,
                            rw,
                            rh,
                        )
                        .await;
                    } else {
                        query_in_mini(&app, &full_text);
                    }
                }
                Ok(_) => send_notification("HoverDict OCR", "未识别到文字"),
                Err(e) => {
                    crate::core::log::warn("ocr", &e);
                    send_notification("HoverDict OCR", &e);
                }
            }
            return;
        }

        let ocr_res = tokio::task::spawn_blocking({
            let p = path.clone();
            move || ocr_image_file(&p)
        })
        .await
        .unwrap_or_else(|_| Err("OCR 线程异常".into()));

        let _ = std::fs::remove_file(&path);

        match ocr_res {
            Ok(text) if !text.trim().is_empty() => {
                crate::core::log::info(
                    "ocr",
                    &format!("interactive ok chars={} silent={silent}", text.chars().count()),
                );
                if silent {
                    write_clipboard(&text);
                    let preview: String = text.chars().take(60).collect();
                    send_notification("HoverDict OCR", &format!("已复制识别文字\n{preview}"));
                } else {
                    query_in_mini(&app, &text);
                }
            }
            Ok(_) => send_notification("HoverDict OCR", "未识别到文字"),
            Err(e) => {
                crate::core::log::warn("ocr", &e);
                send_notification("HoverDict OCR", &e);
            }
        }
    });
}

fn format_translation_text(res: &crate::services::TranslationResult) -> Option<String> {
    if res.error.is_some() {
        return None;
    }
    if !res.translated_text.trim().is_empty() {
        return Some(res.translated_text.trim().to_string());
    }
    // For in-place overlays, extract only the first concise meaning rather than multi-line dict definitions.
    if !res.parts.is_empty() {
        for p in &res.parts {
            for m in &p.means {
                let first = m
                    .split(['；', ';', '，', ','])
                    .next()
                    .unwrap_or("")
                    .trim();
                if !first.is_empty() {
                    return Some(first.to_string());
                }
            }
        }
    }
    None
}

/// Race up to 3 enabled matching services concurrently and return the FIRST valid translation
/// so in-place overlays feel as fast as (or faster than) the main translation window.
/// Prioritizes machine translators over dictionary-only services so single-word UI labels
/// render as concise translations instead of verbose dictionary entries.
async fn translate_fastest_race(
    engine: std::sync::Arc<crate::services::ServiceEngine>,
    cfg: std::sync::Arc<crate::core::config::AppConfig>,
    seq: u64,
    text: String,
    target: String,
) -> (String, Option<String>) {
    let is_word = is_single_word_query(&text);
    let is_dict_only = |id: &str| matches!(id, "bing_dict" | "freedict");

    let mut candidates: Vec<String> = cfg
        .service_order
        .iter()
        .filter(|id| {
            !is_dict_only(id)
                && cfg
                    .services
                    .get(*id)
                    .map(|s| s.enabled && s.auto_translate)
                    .unwrap_or(false)
        })
        .take(3)
        .cloned()
        .collect();
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| {
                !is_dict_only(id)
                    && cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false)
            })
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| {
                cfg.services
                    .get(*id)
                    .map(|s| {
                        s.enabled
                            && if is_word { s.query_word } else { s.query_sentence }
                    })
                    .unwrap_or(false)
            })
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates.push("google".into());
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<String, String>>(candidates.len().max(1));
    let total = candidates.len();
    let mut handles: Vec<tauri::async_runtime::JoinHandle<()>> = Vec::with_capacity(total);
    for sid in candidates {
        let eng = engine.clone();
        let c = cfg.clone();
        let t = text.clone();
        let tgt = target.clone();
        let tx_c = tx.clone();
        handles.push(tauri::async_runtime::spawn(async move {
            let res = eng
                .translate_one(seq, &sid, &c, &t, "auto", &tgt, false, |_| {})
                .await;
            let msg = match format_translation_text(&res) {
                Some(ok) => Ok(ok),
                None => Err(res.error.unwrap_or_else(|| "翻译失败".into())),
            };
            let _ = tx_c.send(msg).await;
        }));
    }
    drop(tx);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut last_err: Option<String> = None;
    for _ in 0..total {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(Ok(translated))) => {
                // Immediately cancel losing racers so we don't trigger API 429 rate limits.
                for h in handles {
                    h.abort();
                }
                return (translated, None);
            }
            Ok(Some(Err(e))) => last_err = Some(e),
            _ => break,
        }
    }
    for h in handles {
        h.abort();
    }
    (
        last_err.clone().unwrap_or_else(|| "翻译超时".into()),
        last_err.or_else(|| Some("翻译超时".into())),
    )
}

fn has_translatable_chars(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic())
}

#[allow(clippy::too_many_arguments)]
async fn run_ocr_blocks_overlay(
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
    let seq = st.overlay_seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay_pinned.store(false, Ordering::SeqCst);

    let cfg = std::sync::Arc::new(st.config.lock_safe().clone());
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;

    let mut styled_blocks: Vec<serde_json::Value> = Vec::new();
    let mut work_items: Vec<(usize, String, String, bool)> = Vec::new();

    for b in blocks.iter().take(80) {
        let cleaned = if cfg.auto_remove_line_breaks && b.text.contains('\n') {
            remove_pdf_line_breaks(&b.text)
        } else {
            b.text.trim().to_string()
        };
        if !has_translatable_chars(&cleaned) {
            continue;
        }
        let idx = work_items.len();
        let (bg, fg, dark) = rgb_opt
            .as_ref()
            .map(|rgb| sample_subrect_border_color(rgb, b.x, b.y, b.w, b.h))
            .unwrap_or_else(|| ("#ffffff".into(), "#0f172a".into(), false));

        // Expand each block slightly (2-4px) so original glyph edges never peek out
        let pad_x = (4.0 / iw).min(0.02);
        let pad_y = (2.5 / ih).min(0.015);
        let nx = ((b.x as f64 / iw) - pad_x).clamp(0.0, 0.985);
        let ny = ((b.y as f64 / ih) - pad_y).clamp(0.0, 0.985);
        let nw = ((b.w as f64 / iw) + pad_x * 2.0).clamp(0.02, 1.0 - nx);
        let nh = ((b.h as f64 / ih) + pad_y * 2.0).clamp(0.015, 1.0 - ny);

        let detected = detect_language(&cleaned);
        let target = resolve_target_language(detected, "auto");

        styled_blocks.push(serde_json::json!({
            "idx": idx,
            "x": nx,
            "y": ny,
            "w": nw,
            "h": nh,
            "bg": bg,
            "fg": fg,
            "dark": dark,
            "original": cleaned,
            "text": "",
            "loading": true,
        }));
        work_items.push((idx, cleaned, target, dark));
    }

    if work_items.is_empty() {
        query_in_mini(app, &full_original);
        return;
    }

    let overall_dark = work_items.first().map(|w| w.3).unwrap_or(false);
    let layout = show_overlay_rect(app, rx, ry, rw, rh);
    let _ = app.emit_to(
        "overlay",
        "overlay-state",
        serde_json::json!({
            "state": "blocks",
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

    // Group contiguous blocks sharing the same target language into batches (up to 10 blocks / 1100 chars)
    // to reduce HTTP requests by ~10x and prevent API 429 rate-limits from halting translation halfway.
    let mut batches: Vec<(String, Vec<(usize, String)>)> = Vec::new();
    for (idx, text, target, _) in work_items {
        let single_line = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let need_new = match batches.last() {
            None => true,
            Some((last_tgt, items)) => {
                *last_tgt != target
                    || items.len() >= 10
                    || items.iter().map(|(_, s)| s.chars().count() + 1).sum::<usize>()
                        + single_line.chars().count()
                        > 1100
            }
        };
        if need_new {
            batches.push((target, vec![(idx, single_line)]));
        } else if let Some((_, items)) = batches.last_mut() {
            items.push((idx, single_line));
        }
    }

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(3));
    let mut futs = Vec::with_capacity(batches.len());
    for (target, items) in batches {
        let app_c = app.clone();
        let eng = st.engine.clone();
        let c = cfg.clone();
        let sem_c = sem.clone();
        futs.push(async move {
            let mut results: Vec<(usize, String)> = Vec::with_capacity(items.len());
            if items.len() == 1 {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                let (idx, text) = items.into_iter().next().unwrap();
                let (translated, err) = translate_fastest_race(eng, c, seq, text, target).await;
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                let _ = app_c.emit_to(
                    "overlay",
                    "overlay-block-update",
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
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                translate_fastest_race(eng.clone(), c.clone(), seq, joined, target.clone()).await
            };
            if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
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
                    for ((idx, _), line) in items.into_iter().zip(lines.into_iter()) {
                        let line_s = line.to_string();
                        let _ = app_c.emit_to(
                            "overlay",
                            "overlay-block-update",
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

            // Fallback: translate each block in this batch individually with gentle pacing.
            for (idx, text) in items {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
                    break;
                }
                let (translated, err) =
                    translate_fastest_race(eng.clone(), c.clone(), seq, text, target.clone()).await;
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
                    break;
                }
                let _ = app_c.emit_to(
                    "overlay",
                    "overlay-block-update",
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
    if cfg.auto_copy_translation && st.overlay_seq.load(Ordering::SeqCst) == seq {
        let mut sorted = done;
        sorted.sort_by_key(|(idx, _)| *idx);
        let all_txt = sorted
            .into_iter()
            .filter(|(_, t)| !t.is_empty())
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join("\n");
        if !all_txt.is_empty() {
            let _ = tokio::task::spawn_blocking(move || write_clipboard(&all_txt));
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
        (x, y, w.clamp(120, 1200), h.clamp(32, 760), sw, sh)
    } else if let Some((cx, cy, sw, sh)) = cursor {
        let est_w = ((text.chars().count() as i32) * 10 + 48).clamp(180, 520);
        let est_h = if text.contains('\n') || text.chars().count() > 60 {
            120
        } else {
            54
        };
        (
            (cx - est_w / 2).max(8),
            (cy - est_h / 2).max(8),
            est_w,
            est_h,
            sw,
            sh,
        )
    } else {
        query_in_mini(app, &text);
        return;
    };

    let st = app.state::<AppState>();
    let seq = st.overlay_seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay_pinned.store(false, Ordering::SeqCst);
    let cfg = std::sync::Arc::new(st.config.lock_safe().clone());

    // Sample background color quickly on Windows/macOS (skip Wayland portal spin-up if cold)
    let fallback_colors = || {
        if resolve_dark(&cfg) {
            ("#1a1e28".to_string(), "#f1f5f9".to_string(), true)
        } else {
            ("#ffffff".to_string(), "#0f172a".to_string(), false)
        }
    };
    let (bg, fg, dark) = if !cfg!(target_os = "linux") {
        if let Some((crop, _, _, _, _)) = st
            .capturer
            .capture_region(rx, ry, rw.min(280), rh.min(140), sw, sh)
            .await
        {
            sample_rgb_border_color(&crop)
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
    let _ = app.emit_to(
        "overlay",
        "overlay-state",
        serde_json::json!({
            "state": "blocks",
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
    let (translated, err) =
        translate_fastest_race(st.engine.clone(), cfg.clone(), seq, cleaned, target).await;
    if st.overlay_seq.load(Ordering::SeqCst) != seq {
        return;
    }
    if cfg.auto_copy_translation && err.is_none() && !translated.is_empty() {
        let cp = translated.clone();
        let _ = tokio::task::spawn_blocking(move || write_clipboard(&cp));
    }
    let _ = app.emit_to(
        "overlay",
        "overlay-block-update",
        serde_json::json!({
            "seq": seq,
            "idx": 0,
            "text": translated,
            "error": err,
        }),
    );
}

