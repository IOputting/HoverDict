//! Linux PipeWire multi-monitor interactive snip windows (`SnipWindow`).

#![cfg(target_os = "linux")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hoverdict_core::controller;
use hoverdict_core::state::SnipGeom;
use hoverdict_core::ui_host::AppContext;
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};

use crate::SnipWindow;

pub fn create_snip_windows(
    ctx: &Arc<AppContext>,
    session_id: u64,
    frames: Vec<Arc<image::RgbImage>>,
    geoms: Vec<SnipGeom>,
) -> Vec<SnipWindow> {
    let finished = Arc::new(AtomicBool::new(false));
    let mut windows = Vec::with_capacity(frames.len());
    let expect_cursor_window = geoms.iter().any(|g| g.has_cursor);
    let mut opened_cursor_window = false;

    for (idx, (frame, geom)) in frames.into_iter().zip(geoms).enumerate() {
        let Ok(win) = SnipWindow::new() else {
            continue;
        };
        win.global::<crate::Theme>()
            .set_font_family("Noto Sans CJK SC".into());
        let (fw, fh) = frame.dimensions();
        let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(frame.as_raw(), fw, fh);
        win.set_screenshot(Image::from_rgb8(buf));
        win.set_monitor_idx(idx as i32);

        {
            let ctx_c = Arc::clone(ctx);
            let fin = Arc::clone(&finished);
            win.on_selection_finished(move |mon_idx, x0, y0, x1, y1| {
                if !fin.swap(true, Ordering::SeqCst) {
                    // Synchronously hide and drop all SnipWindows on the UI thread BEFORE
                    // waking the OCR task so no fullscreen dimmer/hint lingers over the overlay.
                    crate::host::hide_all_snip_windows_now();
                    controller::finish_snip(
                        &ctx_c,
                        session_id,
                        mon_idx.max(0) as usize,
                        Some([x0 as f64, y0 as f64, x1 as f64, y1 as f64]),
                    );
                }
            });
        }
        {
            let ctx_c = Arc::clone(ctx);
            let fin = Arc::clone(&finished);
            win.on_cancelled(move |mon_idx| {
                if !fin.swap(true, Ordering::SeqCst) {
                    crate::host::hide_all_snip_windows_now();
                    controller::finish_snip(&ctx_c, session_id, mon_idx.max(0) as usize, None);
                }
            });
        }

        win.window()
            .set_position(slint::PhysicalPosition::new(geom.x, geom.y));
        if win.show().is_err() {
            let _ = win.hide();
            continue;
        }
        let is_x11 = matches!(
            crate::win_native::describe_window_backend(win.window()),
            "xlib" | "xcb"
        );
        if is_x11 {
            // On X11/XWayland, SnipWindow is created with `override_redirect = true`, so
            // exact physical positioning covers 100% of the target monitor (including
            // secondary monitors above/beside primary) with zero GNOME top-bar / Dock offset.
            crate::win_native::position_popup_window(
                win.window(),
                geom.x,
                geom.y,
                geom.w.max(320),
                geom.h.max(200),
                geom.has_cursor,
                true,
            );
        } else {
            let _ = win.window().with_winit_window(|ww| {
                ww.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
                ww.set_decorations(false);
                ww.set_outer_position(winit::dpi::PhysicalPosition::new(geom.x, geom.y));
                let _ = ww.request_inner_size(winit::dpi::PhysicalSize::new(
                    geom.w.max(320) as u32,
                    geom.h.max(200) as u32,
                ));
                let cx = geom.x + geom.w / 2;
                let cy = geom.y + geom.h / 2;
                let target_mon = ww.available_monitors().find(|m| {
                    let p = m.position();
                    let s = m.size();
                    cx >= p.x
                        && cx < p.x + s.width as i32
                        && cy >= p.y
                        && cy < p.y + s.height as i32
                });
                ww.set_fullscreen(Some(winit::window::Fullscreen::Borderless(target_mon)));
            });
        }
        if geom.has_cursor {
            opened_cursor_window = true;
            crate::win_native::force_activate_overlay(win.window());
            win.invoke_focus_root();
        }

        windows.push(win);
    }

    if windows.is_empty() || (expect_cursor_window && !opened_cursor_window) {
        for win in windows.drain(..) {
            let _ = win.hide();
        }
        if !finished.swap(true, Ordering::SeqCst) {
            controller::fail_snip_open(ctx, session_id);
        }
    }

    windows
}
