mod overlay;
#[cfg(target_os = "linux")]
mod snip;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::geometry::monitor_scale_at;
use crate::platform::clipboard::{write_clipboard, write_clipboard_png_bytes};
use crate::platform::ocr::ppocr::formula::{self, Region};
use crate::platform::ocr::qr::{self, QrDetection};
use crate::platform::ocr::{
    capture_interactive_area, ocr_image_file_with_route_cancellable,
    ocr_rgb_blocks_with_route_cancellable, ocr_rgb_text_with_route_cancellable,
    CapturedFileOwnership, OcrBlocksOutcome,
};
use crate::ui_host::{AppContext, UiEvent};

pub use overlay::{reset_overlay_service_stats, show_selection_overlay};

fn show_ocr_toast(ctx: &AppContext, message: impl Into<String>, active: bool) {
    ctx.ui.emit(UiEvent::ShowToast {
        message: message.into(),
        active,
    });
}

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

// Save only masked pixels. Restore in reverse order because detections may
// overlap. Cap the backup at one frame even on densely annotated pages.
fn with_masked_capture<T>(
    rgb: &mut image::RgbImage, regions: &[Region], read: impl FnOnce(&image::RgbImage) -> T,
) -> T {
    use image::imageops::{crop_imm, replace};
    if regions.is_empty() {
        return read(rgb);
    }
    let area: u64 = regions.iter().map(|r| {
        (r.right - r.left) as u64 * (r.bottom - r.top) as u64
    }).sum();
    if area >= u64::from(rgb.width()) * u64::from(rgb.height()) {
        let mut copy = rgb.clone();
        for r in regions {
            r.mask(&mut copy);
        }
        return read(&copy);
    }
    let mut saved = Vec::with_capacity(regions.len());
    for r in regions {
        let patch = crop_imm(
            rgb, r.left as u32, r.top as u32,
            (r.right - r.left) as u32, (r.bottom - r.top) as u32,
        ).to_image();
        saved.push((r.left, r.top, patch));
        r.mask(rgb);
    }
    let result = read(rgb);
    for (x, y, patch) in saved.into_iter().rev() {
        replace(rgb, &patch, i64::from(x), i64::from(y));
    }
    result
}

#[test]
fn overlapping_masks_restore_original_even_on_error() {
    let mut rgb = image::RgbImage::from_pixel(30, 20, image::Rgb([255; 3]));
    rgb.put_pixel(10, 8, image::Rgb([0; 3]));
    let original = rgb.clone();
    let a = Region { inline: true, left: 3, top: 2, right: 14, bottom: 15 };
    let b = Region { left: 9, right: 18, ..a };
    let res = with_masked_capture(&mut rgb, &[a, b], |masked| {
        assert!(blank_after_mask(masked));
        Err::<(), _>("failed")
    });
    assert!(res.is_err());
    assert_eq!(rgb, original);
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

async fn capture_interactive_area_with_pipewire(
    ctx: &Arc<AppContext>,
) -> Option<crate::platform::ocr::CapturedArea> {
    #[cfg(target_os = "linux")]
    {
        let has_pw = !ctx.state.capturer.needs_wayland_auth();
        if has_pw {
            match snip::capture_via_pipewire_snip(ctx).await {
                Some(res) => res,
                None => capture_interactive_area().await,
            }
        } else {
            capture_interactive_area().await
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = ctx;
        capture_interactive_area().await
    }
}

/// Interactive region screenshot that copies the captured image directly to the clipboard
/// without saving any persistent file on disk.
pub fn run_screenshot_copy_flow(ctx: Arc<AppContext>) {
    if ctx
        .state
        .snip
        .ocr_capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        #[cfg(target_os = "macos")]
        show_ocr_toast(&ctx, "截图正在进行，请先完成框选或按 Esc 取消", false);
        return;
    }

    crate::runtime::spawn(async move {
        let _task_guard = ctx.state.begin_task();
        let _capture_guard = OcrCaptureGuard(Arc::clone(&ctx));
        let hid_any = ctx.hide_popup_windows_for_capture();
        if hid_any {
            tokio::time::sleep(Duration::from_millis(160)).await;
        } else {
            #[cfg(target_os = "linux")]
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let captured_opt = capture_interactive_area_with_pipewire(&ctx).await;
        drop(_capture_guard);

        let Some(captured) = captured_opt else {
            return;
        };
        let path = captured.path;
        let _owned_temp = OwnedTempGuard::new(path.clone(), captured.file_ownership);
        let rgb_opt = captured.rgb;

        let copied = tokio::task::spawn_blocking(move || {
            let png_bytes = if rgb_opt.is_none() {
                path.as_ref().and_then(|p| std::fs::read(p).ok())
            } else {
                None
            };
            let ok = write_clipboard_png_bytes(png_bytes.as_deref(), rgb_opt.as_ref());
            // Keep `_owned_temp` alive until after the temp file has been read into memory,
            // then drop immediately so no screenshot file ever persists on disk.
            drop(_owned_temp);
            ok
        })
        .await
        .unwrap_or(false);

        if copied {
            show_ocr_toast(&ctx, "已复制截图到剪贴板", true);
        } else {
            show_ocr_toast(&ctx, "复制截图到剪贴板失败", false);
        }
    });
}

pub fn run_ocr_flow(ctx: Arc<AppContext>, silent: bool) {
    if ctx
        .state
        .snip
        .ocr_capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        #[cfg(target_os = "macos")]
        show_ocr_toast(&ctx, "截图正在进行，请先完成框选或按 Esc 取消", false);
        return;
    }

    crate::runtime::spawn(async move {
        let _task_guard = ctx.state.begin_task();
        let _capture_guard = OcrCaptureGuard(Arc::clone(&ctx));
        let hid_any = ctx.hide_popup_windows_for_capture();
        if hid_any {
            tokio::time::sleep(Duration::from_millis(160)).await;
        } else {
            #[cfg(target_os = "linux")]
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let path_opt = capture_interactive_area_with_pipewire(&ctx).await;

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
        let overlay_route = cfg_snap.ocr.overlay.clone();
        let snip_route = if overlay_requested { overlay_route.clone() } else { cfg_snap.ocr.snip_text.clone() };
        let ocr_cpu_threads = cfg_snap.ocr.cpu_threads;

        let formula_mode = if overlay_requested {
            cfg_snap.ocr.formula_overlay.clone()
        } else {
            cfg_snap.ocr.formula_snip.clone()
        };
        let qr_detect = cfg_snap.ocr_qr_detect;

        if let Some([rx, ry, rw, rh]) = rect_opt.filter(|_| overlay_requested) {
            ctx.state.overlay.set_last_ocr_rect(Some([rx, ry, rw, rh]));
            run_overlay_ocr_on_capture(
                ctx,
                [rx, ry, rw, rh],
                rgb_opt,
                path,
                Some(_owned_temp),
                overlay_route,
                formula_mode,
                ocr_cpu_threads,
                qr_detect,
                false,
            )
            .await;
            return;
        }

        enum SnipTextOutcome {
            Text(String),
            QrOnly(String),
        }

        let ocr_res: Result<SnipTextOutcome, String> = tokio::task::spawn_blocking({
            let p = path.clone();
            let route = snip_route.clone();
            let st_cancel = Arc::clone(&ctx.state);
            move || {
                let is_cancelled = || st_cancel.snip.ocr_seq.load(Ordering::SeqCst) != capture_seq;
                if is_cancelled() {
                    return Err("已取消".into());
                }
                if formula_mode != "off" || qr_detect {
                    let mut rgb = load_capture(rgb_opt, p)?;
                    if is_cancelled() {
                        return Err("已取消".into());
                    }
                    let qrs = if qr_detect {
                        qr::detect_qr_codes(&rgb)
                    } else {
                        Vec::new()
                    };
                    if is_cancelled() {
                        return Err("已取消".into());
                    }
                    let regions = detect_regions(&rgb, &formula_mode, ocr_cpu_threads)?;
                    if is_cancelled() {
                        return Err("已取消".into());
                    }
                    for &r in &regions {
                        r.mask(&mut rgb);
                    }
                    let text = if !regions.is_empty() && blank_after_mask(&rgb) {
                        String::new()
                    } else {
                        ocr_rgb_text_with_route_cancellable(
                            &rgb,
                            &route,
                            ocr_cpu_threads,
                            &is_cancelled,
                        )?
                    };
                    if text.trim().is_empty() {
                        if !qrs.is_empty() {
                            return Ok(SnipTextOutcome::QrOnly(
                                qrs.into_iter()
                                    .map(|q| q.content)
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            ));
                        }
                        if !regions.is_empty() {
                            return Err("仅检测到公式，未更改剪贴板".into());
                        }
                    }
                    return Ok(SnipTextOutcome::Text(text));
                }
                if let Some(ref rgb) = rgb_opt {
                    ocr_rgb_text_with_route_cancellable(rgb, &route, ocr_cpu_threads, &is_cancelled)
                        .map(SnipTextOutcome::Text)
                } else if let Some(ref p) = p {
                    ocr_image_file_with_route_cancellable(
                        p,
                        &route,
                        ocr_cpu_threads,
                        &is_cancelled,
                    )
                    .map(SnipTextOutcome::Text)
                } else {
                    Ok(SnipTextOutcome::Text(String::new()))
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
            Ok(SnipTextOutcome::QrOnly(qr_text)) if !qr_text.trim().is_empty() => {
                // Never auto-transmit QR payloads to online translation services; copy locally only.
                if !write_clipboard(&qr_text) {
                    show_ocr_toast(&ctx, "二维码内容写入剪贴板失败", false);
                    return;
                }
                show_ocr_toast(&ctx, "已复制二维码内容到剪贴板", true);
            }
            Ok(SnipTextOutcome::Text(text)) if !text.trim().is_empty() => {
                crate::core::log::info(
                    "ocr",
                    &format!(
                        "interactive ok chars={} silent={silent}",
                        text.chars().count()
                    ),
                );
                if silent {
                    if !write_clipboard(&text) {
                        show_ocr_toast(&ctx, "写入剪贴板失败", false);
                        return;
                    }
                    let chars = text.chars().count();
                    show_ocr_toast(&ctx, format!("已复制识别文字（{chars} 字）"), true);
                } else {
                    if overlay_requested && rect_opt.is_none() {
                        crate::core::log::info(
                            "ocr",
                            "overlay degraded to mini window: capture tool did not provide screen coordinates",
                        );
                        show_ocr_toast(
                            &ctx,
                            "当前截图方式未返回屏幕坐标，已降级到迷你窗口显示翻译",
                            false,
                        );
                    }
                    ctx.query_in_mini(&text);
                }
            }
            Ok(_) => show_ocr_toast(&ctx, "未识别到文字", false),
            Err(e) => {
                crate::core::log::warn("ocr", &e);
                show_ocr_toast(&ctx, e, false);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn run_overlay_ocr_on_capture(
    ctx: Arc<AppContext>,
    [rx, ry, rw, rh]: [i32; 4],
    rgb_opt: Option<image::RgbImage>,
    path: Option<std::path::PathBuf>,
    owned_temp: Option<OwnedTempGuard>,
    overlay_route: crate::core::config::OcrRouteConfig,
    formula_mode: String,
    ocr_cpu_threads: u32,
    qr_detect: bool,
    preserve_pinned: bool,
) {
    // Allocate overlay generation BEFORE OCR starts so a newer capture immediately
    // supersedes any older in-flight OCR/translation pass.
    let seq = ctx.state.overlay.seq.fetch_add(1, Ordering::SeqCst) + 1;
    ctx.state
        .overlay
        .pinned
        .store(preserve_pinned, Ordering::SeqCst);

    // Show immediate non-blocking status pill right after capture so the user
    // gets instant feedback (<50ms) while the original screen remains 100% readable.
    {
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
            pinned: preserve_pinned,
            truncated_blocks: 0,
            blocks: Vec::new(),
        });
    }

    let parsed = tokio::task::spawn_blocking({
        let p = path;
        let mode = formula_mode;
        let current = Arc::clone(&ctx);
        move || {
            let is_cancelled = || current.state.overlay.seq.load(Ordering::SeqCst) != seq;
            if is_cancelled() {
                return Err("已取消".into());
            }
            let mut rgb = load_capture(rgb_opt, p)?;
            if is_cancelled() {
                return Err("已取消".into());
            }
            let regions = detect_regions(&rgb, &mode, ocr_cpu_threads)?;
            if is_cancelled() {
                return Err("已取消".into());
            }
            let mut leaders = crate::platform::ocr::toc::LeaderCache::default();
            // When formula masking is off, run optional QR detection in parallel with OCR
            // over the shared immutable RGB buffer so it adds ~0 ms to wall-clock latency.
            let (outcome, qrs): (OcrBlocksOutcome, Vec<QrDetection>) =
                if qr_detect && regions.is_empty() {
                    std::thread::scope(|s| {
                        let qr_handle = s.spawn(|| {
                            if is_cancelled() {
                                Vec::new()
                            } else {
                                qr::detect_qr_codes(&rgb)
                            }
                        });
                        let ocr_res = ocr_rgb_blocks_with_route_cancellable(
                            &rgb,
                            &regions,
                            &overlay_route,
                            ocr_cpu_threads,
                            &mut leaders,
                            &is_cancelled,
                        );
                        let qrs = qr_handle.join().unwrap_or_default();
                        ocr_res.map(|o| (o, qrs))
                    })?
                } else {
                    let qrs = if qr_detect && !is_cancelled() {
                        qr::detect_qr_codes(&rgb)
                    } else {
                        Vec::new()
                    };
                    if is_cancelled() {
                        return Err("已取消".into());
                    }
                    let outcome = with_masked_capture(&mut rgb, &regions, |masked| {
                        if !regions.is_empty() && blank_after_mask(masked) {
                            return Ok(OcrBlocksOutcome::Empty);
                        }
                        ocr_rgb_blocks_with_route_cancellable(
                            masked,
                            &regions,
                            &overlay_route,
                            ocr_cpu_threads,
                            &mut leaders,
                            &is_cancelled,
                        )
                    })?;
                    (outcome, qrs)
                };
            Ok::<_, String>((outcome, rgb, regions, leaders, qrs))
        }
    })
    .await
    .unwrap_or_else(|_| Err("OCR 线程异常".into()));

    drop(owned_temp);

    if ctx.state.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }

    match parsed {
        Ok((
            OcrBlocksOutcome::Blocks {
                mut full_text,
                mut blocks,
                img_w,
                img_h,
            },
            rgb,
            regions,
            leaders,
            qrs,
        )) if !blocks.is_empty() || !qrs.is_empty() => {
            if !qrs.is_empty() {
                let before = blocks.len();
                blocks.retain(|b| !qr::overlaps_any_qr((b.x, b.y, b.w, b.h), &qrs));
                if blocks.len() != before {
                    full_text = blocks
                        .iter()
                        .map(|b| b.text.trim())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                }
            }
            crate::core::log::info(
                "ocr",
                &format!(
                    "interactive overlay blocks={} qrs={} chars={}",
                    blocks.len(),
                    qrs.len(),
                    full_text.chars().count()
                ),
            );
            overlay::run_ocr_blocks_overlay(
                &ctx,
                seq,
                full_text,
                blocks,
                qrs,
                img_w,
                img_h,
                rgb,
                leaders,
                &regions,
                [rx, ry, rw, rh],
            )
            .await;
        }
        Ok((_, rgb, regions, leaders, qrs)) if !qrs.is_empty() => {
            let (img_w, img_h) = rgb.dimensions();
            crate::core::log::info(
                "ocr",
                &format!("interactive overlay qr-only qrs={}", qrs.len()),
            );
            overlay::run_ocr_blocks_overlay(
                &ctx,
                seq,
                String::new(),
                Vec::new(),
                qrs,
                img_w,
                img_h,
                rgb,
                leaders,
                &regions,
                [rx, ry, rw, rh],
            )
            .await;
        }
        Ok((_, _, regions, _, _)) if !regions.is_empty() => {
            ctx.destroy_window(crate::ui_host::WindowId::Overlay);
            show_ocr_toast(&ctx, "已保留公式，未检测到其他文字", false);
        }
        Ok((OcrBlocksOutcome::FilteredGraphicOnly, _, _, _, _)) => {
            crate::core::log::info("ocr", "interactive overlay skipped pure-graphic region");
            if ctx.state.overlay.seq.load(Ordering::SeqCst) == seq {
                ctx.destroy_window(crate::ui_host::WindowId::Overlay);
            }
            show_ocr_toast(&ctx, "仅检测到图形，已保留原图", false);
        }
        Ok(_) => {
            if ctx.state.overlay.seq.load(Ordering::SeqCst) == seq {
                ctx.destroy_window(crate::ui_host::WindowId::Overlay);
            }
            show_ocr_toast(&ctx, "未识别到文字", false);
        }
        Err(e) => {
            crate::core::log::warn("ocr", &e);
            if ctx.state.overlay.seq.load(Ordering::SeqCst) == seq {
                ctx.destroy_window(crate::ui_host::WindowId::Overlay);
            }
            show_ocr_toast(&ctx, e, false);
        }
    }
}

/// Manually re-capture and re-translate the last screenshot OCR overlay region
/// (zero background polling; hides our own overlay first to prevent self-capture).
pub fn refresh_last_ocr_region(ctx: Arc<AppContext>) {
    let Some([rx, ry, rw, rh]) = ctx.state.overlay.last_ocr_rect() else {
        return;
    };
    if rw < 16 || rh < 12 {
        return;
    }
    if ctx
        .state
        .snip
        .ocr_capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    let was_pinned = ctx.state.overlay.pinned.load(Ordering::SeqCst);

    crate::runtime::spawn(async move {
        let _task_guard = ctx.state.begin_task();
        let _capture_guard = OcrCaptureGuard(Arc::clone(&ctx));
        // Hide overlay & popups first and wait briefly so the OS compositor clears
        // our own pixels before re-capturing the exact same region.
        let hid_any = ctx.hide_popup_windows_for_capture();
        if hid_any {
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        let (sw, sh) = ctx
            .ui
            .available_monitors()
            .into_iter()
            .find(|m| {
                let cx = rx + rw / 2;
                let cy = ry + rh / 2;
                cx >= m.x && cx < m.x + m.w && cy >= m.y && cy < m.y + m.h
            })
            .map(|m| (m.w, m.h))
            .unwrap_or((1920, 1080));

        let cap = ctx
            .state
            .capturer
            .capture_region(rx, ry, rw, rh, sw, sh)
            .await;
        drop(_capture_guard);

        let Some((rgb, ax, ay, _, _)) = cap else {
            show_ocr_toast(&ctx, "无法直接刷新原选区，请重新框选", false);
            return;
        };

        let cfg_snap = ctx.state.config_snapshot();
        #[cfg(target_os = "macos")]
        let cap_rect = [ax, ay, rw, rh];
        #[cfg(not(target_os = "macos"))]
        let cap_rect = [ax, ay, rgb.width() as i32, rgb.height() as i32];
        run_overlay_ocr_on_capture(
            ctx,
            cap_rect,
            Some(rgb),
            None,
            None,
            cfg_snap.ocr.overlay.clone(),
            cfg_snap.ocr.formula_overlay.clone(),
            cfg_snap.ocr.cpu_threads,
            cfg_snap.ocr_qr_detect,
            was_pinned,
        )
        .await;
    });
}
