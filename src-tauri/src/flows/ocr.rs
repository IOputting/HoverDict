use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Manager};

use crate::platform::clipboard::write_clipboard;
#[cfg(target_os = "linux")]
use crate::platform::cursor::probe_exact_cursor;
use crate::platform::ocr::{capture_interactive_area, ocr_image_file};
use crate::platform::send_notification;
use crate::state::AppState;
use crate::window::{hide_mini, query_in_mini};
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
async fn capture_via_pipewire_snip(app: &AppHandle) -> Option<Option<std::path::PathBuf>> {
    let st = app.state::<AppState>();
    let (cx, cy, sw, sh) = tokio::task::spawn_blocking(probe_exact_cursor)
        .await
        .ok()
        .flatten()
        .unwrap_or((0, 0, 0, 0));
    let (frame, mon_x, mon_y, mon_w, mon_h) = st
        .capturer
        .grab_full_frame_at(cx, cy, sw, sh)
        .await?;
    let jpeg_bytes = tokio::task::spawn_blocking({
        let f = frame.clone();
        move || {
            let mut buf = std::io::Cursor::new(Vec::new());
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 92);
            if enc.encode_image(&f).is_ok() {
                buf.into_inner()
            } else {
                Vec::new()
            }
        }
    })
    .await
    .ok()?;
    if jpeg_bytes.is_empty() {
        return None;
    }
    let data_url = format!("data:image/jpeg;base64,{}", encode_base64(&jpeg_bytes));
    *st.snip_data_url.lock().unwrap_or_else(|e| e.into_inner()) = data_url;

    let (tx, rx) = tokio::sync::oneshot::channel();
    *st.snip_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

    let app_w = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(old) = app_w.get_webview_window("snip") {
            let _ = old.destroy();
        }
        let _ = tauri::WebviewWindowBuilder::new(
            &app_w,
            "snip",
            tauri::WebviewUrl::App("index.html#snip".into()),
        )
        .title("HoverDict Snip")
        .position(mon_x as f64, mon_y as f64)
        .inner_size(mon_w.max(320) as f64, mon_h.max(200) as f64)
        .decorations(false)
        .fullscreen(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(true)
        .visible(false)
        .build();
    });

    let app_fb = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let app_fb2 = app_fb.clone();
        let _ = app_fb.run_on_main_thread(move || {
            if let Some(w) = app_fb2.get_webview_window("snip") {
                if !w.is_visible().unwrap_or(false) {
                    let _ = w.set_fullscreen(true);
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
        });
    });

    let rect = match tokio::time::timeout(Duration::from_secs(60), rx).await {
        Ok(Ok(r)) => r,
        _ => {
            let app_c = app.clone();
            let _ = app.run_on_main_thread(move || {
                if let Some(w) = app_c.get_webview_window("snip") {
                    let _ = w.destroy();
                }
            });
            None
        }
    };
    *st.snip_data_url.lock().unwrap_or_else(|e| e.into_inner()) = String::new();

    let Some([x0, y0, x1, y1]) = rect else {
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
    let out = std::env::temp_dir().join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
    let out_c = out.clone();
    let ok = tokio::task::spawn_blocking(move || {
        let crop = image::imageops::crop_imm(&frame, px0, py0, px1 - px0, py1 - py0).to_image();
        crop.save(&out_c).is_ok()
    })
    .await
    .unwrap_or(false);
    if ok && out.exists() {
        Some(Some(out))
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
            for lbl in ["mini", "pop", "hover"] {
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

        let Some(path) = path_opt else {
            return;
        };
        let res = tokio::task::spawn_blocking({
            let p = path.clone();
            move || ocr_image_file(&p)
        })
        .await;

        let _ = std::fs::remove_file(&path);

        match res {
            Ok(Ok(text)) if !text.trim().is_empty() => {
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
            Ok(Ok(_)) => send_notification("HoverDict OCR", "未识别到文字"),
            Ok(Err(e)) => {
                crate::core::log::warn("ocr", &e);
                send_notification("HoverDict OCR", &e);
            }
            Err(_) => {}
        }
    });
}

