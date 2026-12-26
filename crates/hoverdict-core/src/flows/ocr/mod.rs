mod overlay;
#[cfg(target_os = "linux")]
mod snip;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::geometry::monitor_scale_at;
use crate::platform::clipboard::write_clipboard;
use crate::platform::ocr::ppocr::formula::{self, Region};
use crate::platform::ocr::{
    capture_interactive_area, ocr_image_file_with_route, ocr_rgb_blocks_with_route,
    ocr_rgb_text_with_route, CapturedFileOwnership, OcrBlocksOutcome,
};
use crate::platform::send_notification;
use crate::ui_host::AppContext;

pub use overlay::show_selection_overlay;

struct OwnedTempGuard(Option<std::path::PathBuf>);
impl OwnedTempGuard {
    fn new(path: Option<std::path::PathBuf>, ownership: CapturedFileOwnership) -> Self {
        match ownership {
            CapturedFileOwnership::OwnedTemp => Self(path),
            CapturedFileOwnership::External => Self(None),
        }
    }
}
impl Drop for OwnedTempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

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

fn load_capture(
    rgb: Option<image::RgbImage>,
    path: Option<std::path::PathBuf>,
) -> Result<image::RgbImage, String> {
    if let Some(rgb) = rgb {
        return Ok(rgb);
    }
    image::open(path.ok_or("未获取到截图")?)
        .map(|im| im.into_rgb8())
        .map_err(|e| e.to_string())
}

// A formula-only snip can become a solid surface. Avoid an unnecessary fallback to
// Tesseract on platforms whose native OCR reports empty images as a failed recognition.
fn blank_after_mask(rgb: &image::RgbImage) -> bool {
    let Some(bg) = rgb.get_pixel_checked(0, 0) else {
        return true;
    };
    rgb.pixels()
        .all(|p| (0..3).all(|i| p[i].abs_diff(bg[i]) <= 8))
}

fn detect_regions(rgb: &image::RgbImage, mode: &str, threads: u32) -> Result<Vec<Region>, String> {
    match mode {
        "display" | "display_inline" => formula::detect(rgb, threads, mode == "display_inline")
            .map_err(|e| format!("公式保护不可用，请检查 OCR 组件或关闭保护。{e}")),
        _ => Ok(Vec::new()),
    }
}

#[test]
fn disabled_detection_and_formula_only_capture_do_not_need_ocr() {
    let mut rgb = image::RgbImage::from_pixel(12, 8, image::Rgb([245; 3]));
    rgb.put_pixel(5, 3, image::Rgb([40; 3]));
    assert!(detect_regions(&rgb, "off", 0).unwrap().is_empty());
    assert!(!blank_after_mask(&rgb));
    Region {
        inline: true,
        left: 3,
        top: 1,
        right: 9,
        bottom: 6,
    }
    .mask(&mut rgb);
    assert!(blank_after_mask(&rgb));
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
        let capture_seq = ctx.state.snip.ocr_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let path = captured.path;
        let _owned_temp = OwnedTempGuard::new(path.clone(), captured.file_ownership);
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
        let cfg_snap = ctx.state.config_snapshot();
        let overlay_requested = !silent && cfg_snap.ocr_overlay_replace;
        let use_overlay = overlay_requested && rect_opt.is_some();
        let overlay_route = cfg_snap.ocr.overlay.clone();
        let snip_route = if overlay_requested { overlay_route.clone() } else { cfg_snap.ocr.snip_text.clone() };
        let ocr_cpu_threads = cfg_snap.ocr.cpu_threads;

        let formula_mode = if overlay_requested {
            cfg_snap.ocr.formula_overlay.clone()
        } else {
            cfg_snap.ocr.formula_snip.clone()
        };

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
                    status_text: if formula_mode == "off" {
                        "正在识别文字…  Esc 取消"
                    } else {
                        "正在检测公式和文字…  Esc 取消"
                    }
                    .into(),
                    content_x: layout.content_x,
                    content_y: layout.content_y,
                    content_w: layout.content_w,
                    content_h: layout.content_h,
                    tools_pos: layout.tools_pos,
                    is_selection: false,
                    blocks: Vec::new(),
                });
            }

            let parsed = tokio::task::spawn_blocking({
                let p = path.clone();
                let mode = formula_mode;
                let current = Arc::clone(&ctx);
                move || {
                    let rgb = load_capture(rgb_opt, p)?;
                    let regions = detect_regions(&rgb, &mode, ocr_cpu_threads)?;
                    if current.state.overlay.seq.load(Ordering::SeqCst) != seq {
                        return Err("已取消".into());
                    }
                    let masked = (!regions.is_empty()).then(|| {
                        let mut copy = rgb.clone();
                        for &r in &regions {
                            r.mask(&mut copy);
                        }
                        copy
                    });
                    if masked.as_ref().is_some_and(blank_after_mask) {
                        return Ok((OcrBlocksOutcome::Empty, rgb, regions));
                    }
                    let outcome = ocr_rgb_blocks_with_route(
                        masked.as_ref().unwrap_or(&rgb),
                        &regions,
                        &overlay_route,
                        ocr_cpu_threads,
                    )?;
                    Ok::<_, String>((outcome, rgb, regions))
                }
            })
            .await
            .unwrap_or_else(|_| Err("OCR 线程异常".into()));

            drop(_owned_temp);

            if ctx.state.overlay.seq.load(Ordering::SeqCst) != seq {
                return;
            }

            match parsed {
                Ok((
                    OcrBlocksOutcome::Blocks {
                        full_text,
                        blocks,
                        img_w,
                        img_h,
                    },
                    rgb,
                    regions,
                )) if !blocks.is_empty() => {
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
                            Some(rgb),
                            &regions,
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
                Ok((_, _, regions)) if !regions.is_empty() => {
                    ctx.destroy_window(crate::ui_host::WindowId::Overlay);
                    send_notification("HoverDict OCR", "已保留公式，未检测到其他文字");
                }
                Ok((OcrBlocksOutcome::FilteredGraphicOnly, _, _)) => {
                    crate::core::log::info(
                        "ocr",
                        "interactive overlay skipped pure-graphic region",
                    );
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
            let route = snip_route.clone();
            move || {
                if formula_mode != "off" {
                    let mut rgb = load_capture(rgb_opt, p)?;
                    let regions = detect_regions(&rgb, &formula_mode, ocr_cpu_threads)?;
                    for &r in &regions {
                        r.mask(&mut rgb);
                    }
                    if !regions.is_empty() && blank_after_mask(&rgb) {
                        return Err("仅检测到公式，未更改剪贴板".into());
                    }
                    let text = ocr_rgb_text_with_route(&rgb, &route, ocr_cpu_threads)?;
                    if !regions.is_empty() && text.trim().is_empty() {
                        return Err("仅检测到公式，未更改剪贴板".into());
                    }
                    return Ok(text);
                }
                if let Some(ref rgb) = rgb_opt {
                    ocr_rgb_text_with_route(rgb, &route, ocr_cpu_threads)
                } else if let Some(ref p) = p {
                    ocr_image_file_with_route(p, &route, ocr_cpu_threads)
                } else {
                    Ok(String::new())
                }
            }
        })
        .await
        .unwrap_or_else(|_| Err("OCR 线程异常".into()));

        drop(_owned_temp);

        if ctx.state.snip.ocr_seq.load(Ordering::SeqCst) != capture_seq {
            return;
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
                    if !write_clipboard(&text) {
                        send_notification("HoverDict OCR", "写入剪贴板失败");
                        return;
                    }
                    let chars = text.chars().count();
                    send_notification("HoverDict OCR", &format!("已复制识别文字（{chars} 字）"));
                } else {
                    if overlay_requested && rect_opt.is_none() {
                        crate::core::log::info(
                            "ocr",
                            "overlay degraded to mini window: capture tool did not provide screen coordinates",
                        );
                        send_notification(
                            "HoverDict OCR",
                            "当前截图方式未返回屏幕坐标，已降级到迷你窗口显示翻译",
                        );
                    }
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
