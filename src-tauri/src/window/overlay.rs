#[cfg(target_os = "linux")]
use gtk::prelude::{GtkWindowExt, WidgetExt};
use std::sync::atomic::Ordering;
#[cfg(target_os = "linux")]
use std::time::Duration;
use std::time::Instant;
#[cfg(not(target_os = "macos"))]
use tauri::{PhysicalPosition, PhysicalSize};
use tauri::{AppHandle, Manager};

use super::ensure_window_on_main_thread;
use super::geometry::monitor_work_area_coords;
#[cfg(target_os = "linux")]
use super::geometry::phys_to_gdk_logical;
#[cfg(target_os = "linux")]
use super::platform::force_activate_overlay_linux;
#[cfg(target_os = "windows")]
use super::platform::force_activate_overlay_windows;
use crate::state::AppState;

#[derive(Clone, Copy, Debug)]
pub struct OverlayLayout {
    pub content_x: f64,
    pub content_y: f64,
    pub content_w: f64,
    pub content_h: f64,
    pub tools_pos: &'static str,
}

fn overlay_monitor_bounds(app: &AppHandle, cx: i32, cy: i32) -> (i32, i32, i32, i32, f64, bool) {
    if let Ok(monitors) = app.available_monitors() {
        if !monitors.is_empty() {
            let primary_pos = app
                .primary_monitor()
                .ok()
                .flatten()
                .map(|m| *m.position());
            let bounds_of = |m: &tauri::Monitor| -> (i32, i32, i32, i32, f64, bool) {
                let p = m.position();
                let (wx, wy, ww, wh, sf) = monitor_work_area_coords(m);
                let is_primary = primary_pos
                    .map(|pp| pp.x == p.x && pp.y == p.y)
                    .unwrap_or(false);
                #[cfg(target_os = "macos")]
                {
                    let _ = sf;
                    (wx, wy, ww, wh, 1.0, is_primary)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    (wx, wy, ww, wh, sf, is_primary)
                }
            };
            let picked = monitors
                .iter()
                .find(|m| {
                    let (mx, my, mw, mh, _, _) = bounds_of(m);
                    cx >= mx && cx < mx + mw && cy >= my && cy < my + mh
                })
                .or_else(|| {
                    monitors.iter().min_by_key(|m| {
                        let (mx, my, mw, mh, _, _) = bounds_of(m);
                        let dx = (cx - (mx + mw / 2)) as i64;
                        let dy = (cy - (my + mh / 2)) as i64;
                        dx * dx + dy * dy
                    })
                });
            if let Some(m) = picked {
                return bounds_of(m);
            }
        }
    }
    (0, 0, 7680, 4320, 1.0, true)
}

pub fn show_overlay_rect(app: &AppHandle, rx: i32, ry: i32, rw: i32, rh: i32) -> OverlayLayout {
    if let Ok(mut clicks) = app.state::<AppState>().internal_clicks.try_lock() {
        clicks.insert("overlay".to_string(), Instant::now());
    }
    let cw = rw.clamp(40, 7680);
    let ch = rh.clamp(24, 4320);
    let (mon_x, mon_y, mon_w, mon_h, coord_scale, is_primary) =
        overlay_monitor_bounds(app, rx + cw / 2, ry + ch / 2);

    let rx = rx.clamp(mon_x, (mon_x + mon_w - cw).max(mon_x));
    let ry = ry.clamp(mon_y, (mon_y + mon_h - ch).max(mon_y));

    let gutter_h = (32.0 * coord_scale).round() as i32;
    let min_win_w = (156.0 * coord_scale).round() as i32;
    let top_safe = if cfg!(target_os = "linux") && is_primary {
        mon_y.max((36.0 * coord_scale).round() as i32)
    } else {
        mon_y
    };

    let (win_y, win_h, tools_pos) = if ry - gutter_h >= top_safe {
        (ry - gutter_h, ch + gutter_h, "top")
    } else if ry + ch + gutter_h <= mon_y + mon_h {
        (ry, ch + gutter_h, "bottom")
    } else {
        (ry, ch, "inside")
    };

    let mut win_w = cw.max(min_win_w);
    let mut win_x = if rx + win_w <= mon_x + mon_w {
        rx
    } else {
        (mon_x + mon_w - win_w).max(mon_x)
    };
    win_x = win_x.min(rx);
    if rx + cw > win_x + win_w {
        win_w = rx + cw - win_x;
    }

    let layout = OverlayLayout {
        content_x: (rx - win_x) as f64 / coord_scale,
        content_y: (ry - win_y) as f64 / coord_scale,
        content_w: cw as f64 / coord_scale,
        content_h: ch as f64 / coord_scale,
        tools_pos,
    };

    let ov_seq = app.state::<AppState>().overlay.seq.load(Ordering::SeqCst);
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = ensure_window_on_main_thread(&app_c, "overlay") {
            let w = win_w.clamp(40, 7680);
            let h = win_h.clamp(24, 4320);
            #[cfg(target_os = "macos")]
            {
                let _ = win.set_position(tauri::LogicalPosition::new(win_x as f64, win_y as f64));
                let _ = win.set_size(tauri::LogicalSize::new(w as f64, h as f64));
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = win.set_position(PhysicalPosition::new(win_x, win_y));
                let _ = win.set_size(PhysicalSize::new(w as u32, h as u32));
            }
            let _ = win.show();
            #[cfg(target_os = "macos")]
            {
                let _ = win.set_position(tauri::LogicalPosition::new(win_x as f64, win_y as f64));
                let _ = win.set_size(tauri::LogicalSize::new(w as f64, h as f64));
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = win.set_position(PhysicalPosition::new(win_x, win_y));
                let _ = win.set_size(PhysicalSize::new(w as u32, h as u32));
            }
            #[cfg(target_os = "linux")]
            if let Ok(gtk_win) = win.gtk_window() {
                let (lx, ly, lw, lh) = phys_to_gdk_logical(&app_c, win_x, win_y, w, h);
                let lw = lw.max(40);
                let lh = lh.max(24);
                gtk_win.set_resizable(true);
                gtk_win.set_size_request(-1, -1);
                gtk_win.set_default_size(lw, lh);
                gtk_win.resize(lw, lh);
                gtk_win.move_(lx, ly);
                force_activate_overlay_linux(&gtk_win);
            }
            #[cfg(target_os = "windows")]
            force_activate_overlay_windows(&win);
            let _ = win.set_focus();
        }
    });
    #[cfg(target_os = "linux")]
    {
        let app_c2 = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let app_c3 = app_c2.clone();
            let _ = app_c2.run_on_main_thread(move || {
                if app_c3.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != ov_seq {
                    return;
                }
                if let Some(win) = app_c3.get_webview_window("overlay") {
                    if win.is_visible().unwrap_or(false) {
                        let w = win_w.clamp(40, 7680);
                        let h = win_h.clamp(24, 4320);
                        let _ = win.set_position(PhysicalPosition::new(win_x, win_y));
                        let _ = win.set_size(PhysicalSize::new(w as u32, h as u32));
                        if let Ok(gtk_win) = win.gtk_window() {
                            let (lx, ly, lw, lh) = phys_to_gdk_logical(&app_c3, win_x, win_y, w, h);
                            gtk_win.resize(lw.max(40), lh.max(24));
                            gtk_win.move_(lx, ly);
                            force_activate_overlay_linux(&gtk_win);
                        }
                        let _ = win.set_focus();
                    }
                }
            });
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = ov_seq;
    layout
}
