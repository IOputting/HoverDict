mod geometry;
mod managed;
mod overlay;
mod platform;

use tauri::{AppHandle, Emitter, Manager};

use crate::core::config::AppConfig;
use crate::core::sync::LockExt;
use crate::platform::detect_system_dark_mode;
use crate::platform::tts::stop_speaking;
use crate::state::AppState;

pub use geometry::{
    apply_geometry, clamp_pos, clamp_pos_for_app, clamp_rect_to_work_area, monitor_rect_at,
    monitor_scale_at, pick_monitor_rect, place_avoiding_cursor, save_window_geom, MonitorRect,
};
#[cfg(target_os = "linux")]
pub use geometry::phys_to_gdk_logical;
pub use managed::{hide_mini, query_in_mini, show_managed_window, show_popup_at, toggle_mini};
pub use overlay::{show_overlay_rect, OverlayLayout};
pub use platform::{apply_native_win_icon, configure_popup_window};

pub fn resolve_dark(cfg: &AppConfig) -> bool {
    match cfg.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => detect_system_dark_mode(),
    }
}

/// Lazily create a managed WebView window on the main thread if it does not exist yet.
/// Keeping rarely used windows (`settings`, `overlay`, `pop`, `hover`) off until needed
/// cuts idle WebView2 memory in half.
pub fn ensure_window_on_main_thread(app: &AppHandle, label: &str) -> Option<tauri::WebviewWindow> {
    if let Some(existing) = app.get_webview_window(label) {
        return Some(existing);
    }
    let url = tauri::WebviewUrl::App(format!("index.html#{label}").into());
    let win = match label {
        "settings" => {
            let built = tauri::WebviewWindowBuilder::new(app, label, url)
                .title("HoverDict 设置")
                .inner_size(720.0, 520.0)
                .min_inner_size(580.0, 440.0)
                .resizable(true)
                .visible(false)
                .build()
                .ok()?;
            apply_native_win_icon(&built);
            built
        }
        "pop" => {
            let b = tauri::WebviewWindowBuilder::new(app, label, url)
                .title("")
                .inner_size(36.0, 36.0)
                .min_inner_size(36.0, 36.0)
                .resizable(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .decorations(false)
                .shadow(false)
                .focused(false)
                .visible(false);
            #[cfg(not(target_os = "macos"))]
            let b = b.transparent(true);
            let built = b.build().ok()?;
            configure_popup_window(&built);
            built
        }
        "hover" => {
            let b = tauri::WebviewWindowBuilder::new(app, label, url)
                .title("")
                .inner_size(320.0, 180.0)
                .resizable(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .decorations(false)
                .shadow(false)
                .focused(false)
                .visible(false);
            #[cfg(not(target_os = "macos"))]
            let b = b.transparent(true);
            let built = b.build().ok()?;
            configure_popup_window(&built);
            built
        }
        "overlay" => {
            let b = tauri::WebviewWindowBuilder::new(app, label, url)
                .title("")
                .inner_size(320.0, 120.0)
                .resizable(true)
                .always_on_top(true)
                .skip_taskbar(true)
                .decorations(false)
                .shadow(false)
                .focused(true)
                .visible(false);
            #[cfg(not(target_os = "macos"))]
            let b = b.transparent(true);
            let built = b.build().ok()?;
            configure_popup_window(&built);
            built
        }
        _ => return None,
    };
    Some(win)
}

pub fn destroy_window(app: &AppHandle, label: &str) {
    let state = app.state::<AppState>();
    if label == "overlay" {
        state.overlay.reset();
    } else if label == "hover" {
        state.hover.reset();
        maybe_stop_tts(&state);
    } else if label == "settings" {
        crate::platform::hotkeys::set_hotkey_recording(false);
    }
    let app_c = app.clone();
    let lbl = label.to_string();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window(&lbl) {
            let _ = win.destroy();
        }
    });
}

pub fn emit_hover_state(app: &AppHandle, payload: serde_json::Value) {
    let state = app.state::<AppState>();
    *state.hover.latest_state.lock_safe() = Some(payload.clone());
    let _ = app.emit_to("hover", "hover-state", payload);
}

pub fn emit_overlay_state(app: &AppHandle, payload: serde_json::Value) {
    let state = app.state::<AppState>();
    *state.overlay.latest_state.lock_safe() = Some(payload.clone());
    state.overlay.latest_blocks.lock_safe().clear();
    let _ = app.emit_to("overlay", "overlay-state", payload);
}

pub fn emit_overlay_block_update(app: &AppHandle, payload: serde_json::Value) {
    let state = app.state::<AppState>();
    state.overlay.latest_blocks.lock_safe().push(payload.clone());
    let _ = app.emit_to("overlay", "overlay-block-update", payload);
}

pub fn maybe_stop_tts(state: &AppState) {
    if state
        .config
        .try_lock()
        .map(|c| c.stop_tts_on_hide)
        .unwrap_or(true)
    {
        stop_speaking();
    }
}
