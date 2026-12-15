#[cfg(target_os = "linux")]
use gtk::prelude::{GtkWindowExt, WidgetExt};
use std::time::{Duration, Instant};
#[cfg(not(target_os = "macos"))]
use tauri::{PhysicalPosition, PhysicalSize};
use tauri::{AppHandle, Emitter, Manager};

#[cfg(target_os = "linux")]
use super::geometry::phys_to_gdk_logical;
#[cfg(not(target_os = "macos"))]
use super::geometry::monitor_scale_at;
use super::geometry::{apply_geometry, place_avoiding_cursor, save_window_geom};
use super::{ensure_window_on_main_thread, maybe_stop_tts};
use crate::platform::cursor::probe_exact_cursor;
use crate::state::AppState;

pub fn show_popup_at(app: &AppHandle, label: &str, px: i32, py: i32) {
    if let Ok(mut clicks) = app.state::<AppState>().internal_clicks.try_lock() {
        clicks.insert(label.to_string(), Instant::now());
    }
    let app_c = app.clone();
    let lbl = label.to_string();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = ensure_window_on_main_thread(&app_c, &lbl) {
            #[cfg(target_os = "macos")]
            let _ = win.set_position(tauri::LogicalPosition::new(px as f64, py as f64));
            #[cfg(not(target_os = "macos"))]
            let _ = win.set_position(PhysicalPosition::new(px, py));
            if lbl == "pop" {
                let _ = win.set_size(tauri::LogicalSize::new(36.0, 36.0));
            } else if lbl == "hover" {
                let _ = win.set_size(tauri::LogicalSize::new(320.0, 180.0));
            }
            let _ = win.show();
            #[cfg(target_os = "macos")]
            let _ = win.set_position(tauri::LogicalPosition::new(px as f64, py as f64));
            #[cfg(not(target_os = "macos"))]
            let _ = win.set_position(PhysicalPosition::new(px, py));
            #[cfg(target_os = "linux")]
            if let Ok(gtk_win) = win.gtk_window() {
                let (lx, ly, _, _) = phys_to_gdk_logical(&app_c, px, py, 36, 36);
                if lbl == "pop" {
                    gtk_win.set_size_request(36, 36);
                    gtk_win.resize(36, 36);
                }
                gtk_win.move_(lx, ly);
            }
        }
    });
    #[cfg(target_os = "linux")]
    {
        let app_c2 = app.clone();
        let lbl2 = label.to_string();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let app_c3 = app_c2.clone();
            let _ = app_c2.run_on_main_thread(move || {
                if let Some(win) = app_c3.get_webview_window(&lbl2) {
                    if win.is_visible().unwrap_or(false) {
                        let _ = win.set_position(PhysicalPosition::new(px, py));
                        if let Ok(gtk_win) = win.gtk_window() {
                            let (lx, ly, _, _) = phys_to_gdk_logical(&app_c3, px, py, 36, 36);
                            gtk_win.move_(lx, ly);
                        }
                    }
                }
            });
        });
    }
}

pub fn show_managed_window(app: &AppHandle, label: &str) {
    let app_c = app.clone();
    let lbl = label.to_string();
    let follow_cursor = lbl == "mini"
        && app
            .state::<AppState>()
            .config
            .try_lock()
            .map(|c| c.mini_follow_cursor)
            .unwrap_or(false);
    let cursor_opt = if follow_cursor {
        probe_exact_cursor()
    } else {
        None
    };

    let _ = app.run_on_main_thread(move || {
        if let Some(win) = ensure_window_on_main_thread(&app_c, &lbl) {
            let state = app_c.state::<AppState>();
            let saved_mini = if lbl == "mini" {
                if let Ok(mut t) = state.mini.shown_at.try_lock() {
                    *t = Instant::now();
                }
                if let Ok(mut t) = state.mini.geom_at.try_lock() {
                    *t = Instant::now();
                }
                state
                    .config
                    .try_lock()
                    .ok()
                    .and_then(|cfg| cfg.window_geometry.get("mini").copied())
            } else {
                None
            };
            if lbl == "mini" {
                if let Some((cx, cy, sw, sh)) = cursor_opt {
                    let w = 360i32;
                    let h = 230i32;
                    let (px, py) = place_avoiding_cursor(&app_c, cx, cy, w, h, sw, sh);
                    #[cfg(target_os = "macos")]
                    {
                        let _ = win.set_size(tauri::LogicalSize::new(w as f64, h as f64));
                        let _ = win.set_position(tauri::LogicalPosition::new(px as f64, py as f64));
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let sf = monitor_scale_at(&app_c, px, py);
                        let pw = (w as f64 * sf).round() as u32;
                        let ph = (h as f64 * sf).round() as u32;
                        let _ = win.set_position(PhysicalPosition::new(px, py));
                        let _ = win.set_size(PhysicalSize::new(pw, ph));
                    }
                    let _ = win.show();
                    #[cfg(target_os = "macos")]
                    let _ = win.set_position(tauri::LogicalPosition::new(px as f64, py as f64));
                    #[cfg(not(target_os = "macos"))]
                    let _ = win.set_position(PhysicalPosition::new(px, py));
                    let _ = win.set_focus();
                    return;
                }
            }
            if let Some(geom) = saved_mini {
                apply_geometry(&win, geom);
            }
            let _ = win.show();
            if let Some(geom) = saved_mini {
                apply_geometry(&win, geom);
            }
            let _ = win.set_focus();
        }
    });
}

pub fn hide_mini(win: &tauri::WebviewWindow, state: &AppState) {
    save_window_geom(win.app_handle(), win, state, "mini", true);
    maybe_stop_tts(state);
    let _ = win.hide();
}

pub fn toggle_mini(app: &AppHandle) {
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window("mini") {
            let state = app_c.state::<AppState>();
            if win.is_visible().unwrap_or(false) {
                let shown_age = state
                    .mini
                    .shown_at
                    .try_lock()
                    .map(|t| t.elapsed())
                    .unwrap_or_default();
                if shown_age < Duration::from_millis(450) {
                    return;
                }
                hide_mini(&win, &state);
            } else {
                show_managed_window(&app_c, "mini");
            }
        }
    });
}

pub fn query_in_mini(app: &AppHandle, text: &str) {
    show_managed_window(app, "mini");
    let _ = app.emit_to("mini", "set-query", text.to_string());
}
