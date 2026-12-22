mod overlay;
#[cfg(target_os = "linux")]
mod snip;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::geometry::monitor_scale_at;
use crate::platform::clipboard::write_clipboard;
use crate::platform::ocr::{
    capture_interactive_area, ocr_image_blocks, ocr_image_file, ocr_rgb_blocks, ocr_rgb_text,
    OcrBlocksOutcome,
};
use crate::platform::send_notification;
use crate::ui_host::AppContext;

pub use overlay::show_selection_overlay;

struct OcrCaptureGuard(Arc<AppContext>);
impl Drop for OcrCaptureGuard {
    fn drop(&mut self) {
        let ctx = Arc::clone(&self.0);
        crate::runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            ctx.state.snip.ocr_capturing.store(false, Ordering::SeqCst);
        });
    }
}

pub fn run_ocr_flow(ctx: Arc<AppContext>, silent: bool) {
    if ctx
        .state
        .snip
        .ocr_capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    crate::runtime::spawn(async move {
        let _capture_guard = OcrCaptureGuard(Arc::clone(&ctx));
        let hid_any = ctx.hide_popup_windows_for_capture();
        if hid_any {
            tokio::time::sleep(Duration::from_millis(160)).await;
        } else {
            #[cfg(target_os = "linux")]
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let path_opt = {
            #[cfg(target_os = "linux")]
            {
                let has_pw = !ctx.state.capturer.needs_wayland_auth();
                if has_pw {
                    match snip::capture_via_pipewire_snip(&ctx).await {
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
        let rgb_opt = captured.rgb;
        let rect_opt = captured.rect.map(|[rx, ry, rw, rh]| {
            if captured.rect_is_logical && !cfg!(target_os = "macos") {
                let sf = monitor_scale_at(ctx.ui.as_ref(), rx + rw / 2, ry + rh / 2);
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
        let use_overlay =
            !silent && rect_opt.is_some() && ctx.state.config_snapshot().ocr_overlay_replace;

        if use_overlay {
            // Allocate overlay generation BEFORE OCR starts so a newer capture immediately
            // supersedes any older in-flight OCR/translation pass.
            let seq = ctx.state.overlay.seq.fetch_add(1, Ordering::SeqCst) + 1;
            ctx.state.overlay.pinned.store(false, Ordering::SeqCst);

            // Show immediate non-blocking status pill right after mouse release so the user
            // gets instant feedback (<50ms) while the original screen remains 100% readable.
            if let Some([rx, ry, rw, rh]) = rect_opt {
                let dark = crate::ui_host::resolve_dark(&ctx.state.config_snapshot());
                let layout = ctx.ui.show_overlay_rect(rx, ry, rw, rh);
                ctx.emit_overlay_state(crate::ui_host::OverlayStatePayload {
                    seq,
                    dark,
                    original: String::new(),
                    status_text: "正在识别文字…  Esc 取消".into(),
                    content_x: layout.content_x,
                    content_y: layout.content_y,
                    content_w: layout.content_w,
                    content_h: layout.content_h,
                    tools_pos: layout.tools_pos,
                    blocks: Vec::new(),
                });
            }

            let parsed = tokio::task::spawn_blocking({
                let p = path.clone();
                move || {
                    if let Some(rgb) = rgb_opt {
                        let ocr = ocr_rgb_blocks(&rgb);
                        (ocr, Some(rgb))
                    } else if let Some(ref p) = p {
                        let ocr = ocr_image_blocks(p);
                        let rgb = image::open(p).ok().map(|i| i.to_rgb8());
                        (ocr, rgb)
                    } else {
                        (Ok(OcrBlocksOutcome::Empty), None)
                    }
                }
            })
            .await
            .unwrap_or_else(|_| (Err("OCR 线程异常".into()), None));

            if let Some(ref p) = path {
                let _ = std::fs::remove_file(p);
            }

            if ctx.state.overlay.seq.load(Ordering::SeqCst) != seq {
                return;
            }

            match parsed.0 {
                Ok(OcrBlocksOutcome::Blocks {
                    full_text,
                    blocks,
                    img_w,
                    img_h,
                }) if !blocks.is_empty() => {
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
                            &ctx,
                            seq,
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
                        ctx.query_in_mini(&full_text);
                    }
                }
                Ok(OcrBlocksOutcome::FilteredGraphicOnly) => {
                    crate::core::log::info("ocr", "interactive overlay skipped pure-graphic region");
                    if ctx.state.overlay.seq.load(Ordering::SeqCst) == seq {
                        ctx.destroy_window(crate::ui_host::WindowId::Overlay);
                    }
                    send_notification("HoverDict OCR", "仅检测到图形，已保留原图");
                }
                Ok(_) => {
                    if ctx.state.overlay.seq.load(Ordering::SeqCst) == seq {
                        ctx.destroy_window(crate::ui_host::WindowId::Overlay);
                    }
                    send_notification("HoverDict OCR", "未识别到文字");
                }
                Err(e) => {
                    crate::core::log::warn("ocr", &e);
                    if ctx.state.overlay.seq.load(Ordering::SeqCst) == seq {
                        ctx.destroy_window(crate::ui_host::WindowId::Overlay);
                    }
                    send_notification("HoverDict OCR", &e);
                }
            }
            return;
        }

        let ocr_res = tokio::task::spawn_blocking({
            let p = path.clone();
            move || {
                if let Some(ref rgb) = rgb_opt {
                    ocr_rgb_text(rgb)
                } else if let Some(ref p) = p {
                    ocr_image_file(p)
                } else {
                    Ok(String::new())
                }
            }
        })
        .await
        .unwrap_or_else(|_| Err("OCR 线程异常".into()));

        if let Some(ref p) = path {
            let _ = std::fs::remove_file(p);
        }

        match ocr_res {
            Ok(text) if !text.trim().is_empty() => {
                crate::core::log::info(
                    "ocr",
                    &format!(
                        "interactive ok chars={} silent={silent}",
                        text.chars().count()
                    ),
                );
                if silent {
                    write_clipboard(&text);
                    let preview: String = text.chars().take(60).collect();
                    send_notification("HoverDict OCR", &format!("已复制识别文字\n{preview}"));
                } else {
                    ctx.query_in_mini(&text);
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
