mod overlay;
#[cfg(target_os = "linux")]
mod snip;

use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Manager};

use crate::core::sync::LockExt;
use crate::platform::clipboard::write_clipboard;
use crate::platform::ocr::{capture_interactive_area, ocr_image_blocks, ocr_image_file};
use crate::platform::send_notification;
use crate::state::AppState;
use crate::window::{hide_mini, query_in_mini};

pub use overlay::show_selection_overlay;
#[cfg(target_os = "linux")]
pub use snip::present_snip_window;

struct OcrCaptureGuard(AppHandle);
impl Drop for OcrCaptureGuard {
    fn drop(&mut self) {
        let app_clear = self.0.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            app_clear
                .state::<AppState>()
                .ocr_capturing
                .store(false, Ordering::SeqCst);
        });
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
        let _capture_guard = OcrCaptureGuard(app.clone());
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
                        } else if lbl == "overlay" {
                            st.overlay_pinned.store(false, Ordering::SeqCst);
                            *st.latest_overlay_state.lock_safe() = None;
                            st.latest_overlay_blocks.lock_safe().clear();
                            let _ = w.destroy();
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
                    match snip::capture_via_pipewire_snip(&app).await {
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

        drop(_capture_guard);

        let Some(captured) = path_opt else {
            return;
        };
        let path = captured.path;
        let rect_opt = captured.rect.map(|[rx, ry, rw, rh]| {
            if captured.rect_is_logical && !cfg!(target_os = "macos") {
                let sf = crate::window::monitor_scale_at(&app, rx + rw / 2, ry + rh / 2);
                [
                    (rx as f64 * sf).round() as i32,
                    (ry as f64 * sf).round() as i32,
                    (rw as f64 * sf).round() as i32,
                    (rh as f64 * sf).round() as i32,
                ]
            } else {
                [rx, ry, rw, rh]
            }
        });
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
                        overlay::run_ocr_blocks_overlay(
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
