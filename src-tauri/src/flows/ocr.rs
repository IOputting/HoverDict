use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::{is_single_word_query, remove_pdf_line_breaks};
use crate::platform::clipboard::write_clipboard;
#[cfg(target_os = "linux")]
use crate::platform::cursor::probe_exact_cursor;
#[cfg(target_os = "linux")]
use crate::platform::ocr::CapturedArea;
use crate::platform::ocr::{capture_interactive_area, ocr_image_file};
use crate::platform::send_notification;
use crate::state::AppState;
use crate::window::{hide_mini, query_in_mini, resolve_dark, show_overlay_rect};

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

/// Sample the 2px perimeter of a cropped screenshot to estimate the page/app background color
/// so the in-place translation overlay blends naturally over the original text.
fn sample_border_bg_color(path: &std::path::Path) -> (String, String, bool) {
    let Ok(img) = image::open(path) else {
        return ("#ffffff".to_string(), "#0f172a".to_string(), false);
    };
    sample_rgb_border_color(&img.to_rgb8())
}
#[cfg(target_os = "linux")]
fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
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

    *st.snip_data_urls.lock().unwrap_or_else(|e| e.into_inner()) = data_urls;
    {
        let mut gmap = st.snip_geoms.lock().unwrap_or_else(|e| e.into_inner());
        gmap.clear();
        for (lbl, mx, my, mw, mh, _) in &geoms {
            gmap.insert(lbl.clone(), [*mx, *my, *mw, *mh]);
        }
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    *st.snip_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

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
    st.snip_data_urls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    st.snip_geoms
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();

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

        let (ocr_res, bg_style) = tokio::task::spawn_blocking({
            let p = path.clone();
            move || {
                let style = if use_overlay {
                    Some(sample_border_bg_color(&p))
                } else {
                    None
                };
                let ocr = ocr_image_file(&p);
                (ocr, style)
            }
        })
        .await
        .unwrap_or_else(|_| (Err("OCR 线程异常".into()), None));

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
                } else if use_overlay {
                    if let (Some([rx, ry, rw, rh]), Some((bg, fg, dark))) = (rect_opt, bg_style) {
                        run_ocr_overlay_replace(&app, text, rx, ry, rw, rh, bg, fg, dark).await;
                    } else {
                        query_in_mini(&app, &text);
                    }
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

async fn run_ocr_overlay_replace(
    app: &AppHandle,
    raw_text: String,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    bg: String,
    fg: String,
    dark: bool,
) {
    let st = app.state::<AppState>();
    let seq = st.overlay_seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay_pinned.store(false, Ordering::SeqCst);

    let cfg = st.config.lock_safe().clone();
    let cleaned = if cfg.auto_remove_line_breaks && raw_text.contains('\n') {
        remove_pdf_line_breaks(&raw_text)
    } else {
        raw_text.trim().to_string()
    };

    show_overlay_rect(app, rx, ry, rw, rh);
    let _ = app.emit_to(
        "overlay",
        "overlay-state",
        serde_json::json!({
            "state": "loading",
            "bg": bg,
            "fg": fg,
            "dark": dark,
            "original": cleaned,
        }),
    );

    let detected = detect_language(&cleaned);
    let target = resolve_target_language(detected, "auto");
    let is_word = is_single_word_query(&cleaned);

    let svc_id = cfg
        .service_order
        .iter()
        .find(|id| {
            cfg.services
                .get(*id)
                .map(|s| s.enabled && if is_word { s.query_word } else { s.query_sentence })
                .unwrap_or(false)
        })
        .or_else(|| {
            cfg.service_order
                .iter()
                .find(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
        })
        .cloned()
        .unwrap_or_else(|| "google".into());

    let app_stream = app.clone();
    let bg_s = bg.clone();
    let fg_s = fg.clone();
    let orig_s = cleaned.clone();
    let mut res = st
        .engine
        .translate_one(seq, &svc_id, &cfg, &cleaned, "auto", &target, false, move |partial| {
            let _ = app_stream.emit_to(
                "overlay",
                "overlay-state",
                serde_json::json!({
                    "state": "result",
                    "text": partial.translated_text,
                    "original": orig_s,
                    "bg": bg_s,
                    "fg": fg_s,
                    "dark": dark,
                    "service_name": partial.service_name,
                    "streaming": true,
                }),
            );
        })
        .await;

    if st.overlay_seq.load(Ordering::SeqCst) != seq {
        return;
    }

    if res.error.is_some() || (res.translated_text.trim().is_empty() && res.parts.is_empty()) {
        if let Some(fb_id) = cfg
            .service_order
            .iter()
            .find(|id| **id != svc_id && cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
            .cloned()
        {
            let fb = st
                .engine
                .translate_one(seq, &fb_id, &cfg, &cleaned, "auto", &target, false, |_| {})
                .await;
            if fb.error.is_none() && (!fb.translated_text.trim().is_empty() || !fb.parts.is_empty())
            {
                res = fb;
            }
        }
    }

    if st.overlay_seq.load(Ordering::SeqCst) != seq {
        return;
    }

    let final_text = if !res.translated_text.trim().is_empty() {
        res.translated_text.trim().to_string()
    } else if !res.parts.is_empty() {
        res.parts
            .iter()
            .map(|p| {
                if p.pos.is_empty() {
                    p.means.join("；")
                } else {
                    format!("{} {}", p.pos, p.means.join("；"))
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        res.error
            .clone()
            .unwrap_or_else(|| "翻译失败，请点击右上角打开翻译窗口重试".into())
    };

    if cfg.auto_copy_translation && res.error.is_none() && !final_text.is_empty() {
        let cp = final_text.clone();
        let _ = tokio::task::spawn_blocking(move || write_clipboard(&cp));
    }

    let _ = app.emit_to(
        "overlay",
        "overlay-state",
        serde_json::json!({
            "state": "result",
            "text": final_text,
            "original": cleaned,
            "bg": bg,
            "fg": fg,
            "dark": dark,
            "service_name": res.service_name,
            "error": res.error,
            "streaming": false,
        }),
    );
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
        (x, y, w.clamp(160, 760), h.clamp(44, 420), sw, sh)
    } else if let Some((cx, cy, sw, sh)) = cursor {
        let est_w = ((text.chars().count() as i32) * 10 + 48).clamp(180, 480);
        let est_h = if text.contains('\n') || text.chars().count() > 60 {
            110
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
    let (bg, fg, dark) = if !st.capturer.needs_wayland_auth() {
        if let Some((crop, _, _, _, _)) = st
            .capturer
            .capture_region(rx, ry, rw.min(280), rh.min(140), sw, sh)
            .await
        {
            sample_rgb_border_color(&crop)
        } else {
            let is_dark = resolve_dark(&st.config.lock_safe());
            if is_dark {
                ("#1a1e28".into(), "#f1f5f9".into(), true)
            } else {
                ("#ffffff".into(), "#0f172a".into(), false)
            }
        }
    } else {
        let is_dark = resolve_dark(&st.config.lock_safe());
        if is_dark {
            ("#1a1e28".into(), "#f1f5f9".into(), true)
        } else {
            ("#ffffff".into(), "#0f172a".into(), false)
        }
    };

    run_ocr_overlay_replace(app, text, rx, ry, rw, rh, bg, fg, dark).await;
}

