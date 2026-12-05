#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
mod platform;
mod services;

#[cfg(target_os = "linux")]
use gtk::prelude::{GtkWindowExt, WidgetExt};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State, WindowEvent};

use crate::core::cache::{
    purge_temp_files, purge_tts_disk_cache, INTERNAL_CLICK_TTL, JANITOR_INITIAL_DELAY,
    JANITOR_INTERVAL, PENDING_SELECTION_TTL,
};
use crate::core::config::{AppConfig, ServiceConfig};
use crate::core::lang::{detect_language, lang_label, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::truncate_chars;
use crate::platform::clipboard::write_clipboard;
use crate::platform::cursor::{probe_exact_cursor, query_pointer_fast};
#[cfg(target_os = "linux")]
use crate::platform::hotkeys::has_evdev_access;
use crate::platform::hotkeys::{
    check_hotkey_conflicts, notify_listener_config_changed, start_input_listener,
    sync_gnome_hotkeys, InputAction, ListenerConfig,
};
use crate::platform::ipc;
use crate::platform::ocr::{
    capture_interactive_area, ocr_image_file, ocr_word_at_crop_with_hints, HoverOcrHints,
};
use crate::platform::screencast::SilentCapturer;
use crate::platform::selection::{self, TargetCtx};
use crate::platform::tts::{speak_start, speak_toggle, stop_speaking};
use crate::platform::{desktop_env, detect_system_dark_mode, send_notification, sync_autostart};
use crate::services::{resolve_service_icon, ServiceEngine, TranslationResult};

const MAX_SELECTION_CHARS: usize = 8000;

#[allow(dead_code)]
enum PendingSelection {
    None,
    Ready { text: String, at: Instant },
    Deferred { ctx: TargetCtx },
}

impl PendingSelection {
    fn is_expired(&self) -> bool {
        match self {
            Self::None => false,
            Self::Ready { at, .. } => at.elapsed() >= PENDING_SELECTION_TTL,
            Self::Deferred { ctx } => ctx.captured_at.elapsed() >= PENDING_SELECTION_TTL,
        }
    }
}

struct AppState {
    config: Mutex<AppConfig>,
    engine: Arc<ServiceEngine>,
    capturer: Arc<SilentCapturer>,
    listener_cfg: Arc<Mutex<ListenerConfig>>,
    query_seq: AtomicU64,
    hover_seq: AtomicU64,
    geom_save_gen: AtomicU64,
    mini_pinned: AtomicBool,
    hover_card_hovered: AtomicBool,
    ocr_capturing: AtomicBool,
    mini_shown_at: Mutex<Instant>,
    mini_geom_at: Mutex<Instant>,
    internal_clicks: Mutex<HashMap<String, Instant>>,
    pending_selection: Mutex<PendingSelection>,
    #[allow(dead_code)]
    last_primary_text: Mutex<String>,
    snip_data_url: Mutex<String>,
    snip_tx: Mutex<Option<tokio::sync::oneshot::Sender<Option<[f64; 4]>>>>,
    just_updated_version: Mutex<Option<String>>,
    exe_path: String,
}

#[derive(Serialize, Clone)]
struct ThemeInfo {
    dark: bool,
    font_size: u32,
}

#[derive(Serialize, Clone)]
struct QueryMeta {
    query_id: u64,
    detected_lang: String,
    detected_label: String,
    target_lang: String,
    target_label: String,
    services: Vec<ServiceCardInit>,
}

#[derive(Serialize, Clone)]
struct ServiceCardInit {
    service_id: String,
    service_name: String,
    icon: String,
}

#[derive(Serialize, Clone)]
struct SaveConfigResponse {
    ok: bool,
    conflicts: Vec<String>,
}

fn resolve_dark(cfg: &AppConfig) -> bool {
    match cfg.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => detect_system_dark_mode(),
    }
}

fn clamp_pos_for_app(app: &AppHandle, x: i32, y: i32, w: i32, h: i32, sw: i32, sh: i32) -> (i32, i32) {
    if let Ok(monitors) = app.available_monitors() {
        // On Linux single-monitor, keep the battle-tested original clamp_pos;
        // on multi-monitor Linux or any Windows/macOS setup, clamp to the active monitor.
        #[cfg(target_os = "linux")]
        let use_monitor_clamp = monitors.len() > 1;
        #[cfg(not(target_os = "linux"))]
        let use_monitor_clamp = !monitors.is_empty();

        if use_monitor_clamp {
            let mon_bounds = |m: &tauri::Monitor| -> (i32, i32, i32, i32, i32, i32) {
                let p = m.position();
                let s = m.size();
                #[cfg(target_os = "macos")]
                {
                    // On macOS, probe_exact_cursor() returns CoreGraphics logical points,
                    // whereas Tauri Monitor::position/size are in physical pixels.
                    let sf = m.scale_factor().max(0.5);
                    let mx = (p.x as f64 / sf).round() as i32;
                    let my = (p.y as f64 / sf).round() as i32;
                    let mw = (s.width as f64 / sf).round() as i32;
                    let mh = (s.height as f64 / sf).round() as i32;
                    (mx, my, mw, mh, w, h)
                }
                #[cfg(target_os = "linux")]
                {
                    (p.x, p.y, s.width as i32, s.height as i32, w, h)
                }
                #[cfg(target_os = "windows")]
                {
                    let scale = m.scale_factor();
                    let pw = (w as f64 * scale).round() as i32;
                    let ph = (h as f64 * scale).round() as i32;
                    (p.x, p.y, s.width as i32, s.height as i32, pw, ph)
                }
            };
            let picked = monitors
                .iter()
                .find(|m| {
                    let (mx, my, mw, mh, _, _) = mon_bounds(m);
                    x >= mx && x < mx + mw && y >= my && y < my + mh
                })
                .or_else(|| {
                    monitors.iter().min_by_key(|m| {
                        let (mx, my, mw, mh, _, _) = mon_bounds(m);
                        let cx = mx + mw / 2;
                        let cy = my + mh / 2;
                        let dx = (x - cx) as i64;
                        let dy = (y - cy) as i64;
                        dx * dx + dy * dy
                    })
                });
            if let Some(m) = picked {
                let (mx, my, mw, mh, pw, ph) = mon_bounds(m);
                let min_x = mx + 8;
                let max_x = (mx + mw - pw - 8).max(min_x);
                let min_y = my + 8;
                let max_y = (my + mh - ph - 8).max(min_y);
                return (x.clamp(min_x, max_x), y.clamp(min_y, max_y));
            }
        }
    }
    clamp_pos(x, y, w, h, sw, sh)
}

fn clamp_pos(x: i32, y: i32, w: i32, h: i32, sw: i32, sh: i32) -> (i32, i32) {
    let nx = x.clamp(8, (sw - w - 8).max(8));
    let ny = y.clamp(8, (sh - h - 8).max(8));
    (nx, ny)
}

fn configure_popup_window(win: &tauri::WebviewWindow) {
    #[cfg(target_os = "linux")]
    if let Ok(gtk_win) = win.gtk_window() {
        gtk_win.set_decorated(false);
        gtk_win.set_accept_focus(false);
        gtk_win.set_skip_taskbar_hint(true);
        gtk_win.set_skip_pager_hint(true);
        gtk_win.set_keep_above(true);
        gtk_win.set_type_hint(gdk::WindowTypeHint::Tooltip);
        if win.label() == "pop" {
            gtk_win.set_size_request(36, 36);
            gtk_win.set_default_size(36, 36);
            gtk_win.resize(36, 36);
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(hwnd) = win.hwnd() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, GWL_STYLE, WS_BORDER,
                WS_CAPTION, WS_DLGFRAME, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_THICKFRAME,
            };
            #[link(name = "dwmapi")]
            extern "system" {
                fn DwmSetWindowAttribute(
                    hwnd: windows_sys::Win32::Foundation::HWND,
                    dw_attribute: u32,
                    pv_attribute: *const std::ffi::c_void,
                    cb_attribute: u32,
                ) -> i32;
            }
            unsafe {
                let raw = hwnd.0 as windows_sys::Win32::Foundation::HWND;
                let style = GetWindowLongPtrW(raw, GWL_STYLE);
                let strip = (WS_BORDER | WS_THICKFRAME | WS_DLGFRAME | WS_CAPTION) as isize;
                SetWindowLongPtrW(raw, GWL_STYLE, style & !strip);

                let ex = GetWindowLongPtrW(raw, GWL_EXSTYLE);
                SetWindowLongPtrW(
                    raw,
                    GWL_EXSTYLE,
                    ex | (WS_EX_NOACTIVATE as isize) | (WS_EX_TOOLWINDOW as isize),
                );

                // Disable Windows 11 DWM 1px border & auto-rounding on transparent popup windows
                const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
                const DWMWCP_DONOTROUND: u32 = 1;
                const DWMWA_BORDER_COLOR: u32 = 34;
                const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
                let _ = DwmSetWindowAttribute(
                    raw,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &DWMWCP_DONOTROUND as *const u32 as *const _,
                    std::mem::size_of::<u32>() as u32,
                );
                let _ = DwmSetWindowAttribute(
                    raw,
                    DWMWA_BORDER_COLOR,
                    &DWMWA_COLOR_NONE as *const u32 as *const _,
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
        if win.label() == "pop" {
            let _ = win.set_size(tauri::LogicalSize::new(36.0, 36.0));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if win.label() == "pop" {
            let _ = win.set_size(tauri::LogicalSize::new(36.0, 36.0));
        }
    }
}

fn show_popup_at(app: &AppHandle, label: &str, px: i32, py: i32) {
    // Guard newly shown pop/hover windows against an in-flight OutsideClick from the
    // mouse-down of a fast drag or double-click that wakes up ~85ms later.
    if let Ok(mut clicks) = app.state::<AppState>().internal_clicks.try_lock() {
        clicks.insert(label.to_string(), Instant::now());
    }
    let app_c = app.clone();
    let lbl = label.to_string();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window(&lbl) {
            #[cfg(target_os = "linux")]
            if lbl == "pop" {
                let _ = win.set_size(PhysicalSize::new(36, 36));
            }
            #[cfg(target_os = "macos")]
            let _ = win.set_position(tauri::LogicalPosition::new(px as f64, py as f64));
            #[cfg(not(target_os = "macos"))]
            let _ = win.set_position(PhysicalPosition::new(px, py));
            #[cfg(not(target_os = "linux"))]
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
                let sf = win.scale_factor().unwrap_or(1.0).max(0.5);
                let lx = (px as f64 / sf).round() as i32;
                let ly = (py as f64 / sf).round() as i32;
                if lbl == "pop" {
                    gtk_win.set_size_request(36, 36);
                    gtk_win.resize(36, 36);
                }
                gtk_win.move_(lx, ly);
            }
        }
    });
    // On Linux/Mutter, re-apply once 25ms later in case WM finishes mapping asynchronously.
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
                            let sf = win.scale_factor().unwrap_or(1.0).max(0.5);
                            let lx = (px as f64 / sf).round() as i32;
                            let ly = (py as f64 / sf).round() as i32;
                            gtk_win.move_(lx, ly);
                        }
                    }
                }
            });
        });
    }
}

fn apply_geometry(win: &tauri::WebviewWindow, geom: [i32; 4]) {
    let [x, y, w, h] = geom;
    let cw = w.clamp(240, 2560) as u32;
    let ch = h.clamp(160, 2000) as u32;
    let _ = win.set_position(PhysicalPosition::new(x, y));
    let _ = win.set_size(PhysicalSize::new(cw, ch));
}

fn save_window_geom(
    app: &AppHandle,
    win: &tauri::WebviewWindow,
    state: &AppState,
    key: &str,
    immediate: bool,
) {
    if !win.is_visible().unwrap_or(false) {
        return;
    }
    if let (Ok(pos), Ok(size)) = (win.outer_position(), win.inner_size()) {
        if size.width >= 240 && size.height >= 160 && size.width <= 3840 && size.height <= 2400 {
            let geom = [pos.x, pos.y, size.width as i32, size.height as i32];
            let changed = if let Ok(mut cfg) = state.config.try_lock() {
                if cfg.window_geometry.get(key) != Some(&geom) {
                    cfg.window_geometry.insert(key.to_string(), geom);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                let gen = state.geom_save_gen.fetch_add(1, Ordering::SeqCst) + 1;
                if immediate {
                    let cfg_snap = state.config.lock_safe().clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        let _ = cfg_snap.save();
                    });
                } else {
                    let app_c = app.clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let st = app_c.state::<AppState>();
                        if st.geom_save_gen.load(Ordering::SeqCst) == gen {
                            let cfg_snap = st.config.lock_safe().clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = cfg_snap.save();
                            })
                            .await;
                        }
                    });
                }
            }
        }
    }
}

fn show_managed_window(app: &AppHandle, label: &str) {
    let app_c = app.clone();
    let lbl = label.to_string();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window(&lbl) {
            let state = app_c.state::<AppState>();
            let saved_mini = if lbl == "mini" {
                if let Ok(mut t) = state.mini_shown_at.try_lock() {
                    *t = Instant::now();
                }
                if let Ok(mut t) = state.mini_geom_at.try_lock() {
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

fn maybe_stop_tts(state: &AppState) {
    if state.config.try_lock().map(|c| c.stop_tts_on_hide).unwrap_or(true) {
        stop_speaking();
    }
}

fn hide_mini(win: &tauri::WebviewWindow, state: &AppState) {
    save_window_geom(win.app_handle(), win, state, "mini", true);
    maybe_stop_tts(state);
    let _ = win.hide();
}

fn toggle_mini(app: &AppHandle) {
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window("mini") {
            let state = app_c.state::<AppState>();
            if win.is_visible().unwrap_or(false) {
                // Guard against GNOME custom-keybinding + evdev double-firing within a few ms
                let shown_age = state
                    .mini_shown_at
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

fn query_in_mini(app: &AppHandle, text: &str) {
    show_managed_window(app, "mini");
    let _ = app.emit_to("mini", "set-query", text.to_string());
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
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// On GNOME/KDE Wayland, grab the live monitor frame via on-demand PipeWire ScreenCast
/// + a self-drawn Tauri fullscreen `#snip` overlay on the active monitor so OCR capture
/// starts immediately on mouse-up without pressing Enter and never leaves files behind.
/// Returns `None` if PipeWire is unavailable (caller falls back to `capture_interactive_area`),
/// `Some(None)` if user cancelled, or `Some(Some(path))` on successful selection.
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
            // Encode at FULL native screen resolution using high-quality JPEG (q=92):
            // 100% pixel-sharp (no blurry downscale), ~25ms encode, compact ~300KB payload.
            // Final OCR crop still uses the lossless full-resolution `frame`.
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
        // Build hidden on the active monitor's exact coordinates so the window appears
        // right after `img.onload` paints the full-res screenshot (zero flash, multi-monitor safe).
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

    // Safety fallback: ensure the snip window always becomes visible within 250ms even if
    // WebKitGTK delays `img.onload` on a hidden window.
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

fn run_ocr_flow(app: AppHandle, silent: bool) {
    // Atomically prevent re-entrant OCR captures (e.g. holding down the shortcut key)
    // so two fullscreen snipping overlays can never stack on top of each other.
    if app
        .state::<AppState>()
        .ocr_capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    tauri::async_runtime::spawn(async move {
        // Hide HoverDict windows first so they never block the area to capture.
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
            // Even when no HoverDict window was visible (e.g. triggered from system tray menu),
            // wait briefly so the tray popup menu finishes dismissing before PipeWire grabs a frame.
            #[cfg(target_os = "linux")]
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // On Linux Wayland: if PipeWire ScreenCast is already authorized (remembered once
        // permanently), use the fast scaled-preview PipeWire snip overlay so GNOME never
        // pops up the "Share screenshot?" confirmation dialog on every capture.
        // Otherwise fall back to native capture_interactive_area() (gnome-screenshot / Portal).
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

        // Keep ocr_capturing active briefly so the mouse-up from finishing the snip drag is ignored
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

        // Always remove the temporary / portal screenshot image after OCR completes
        // so OCR captures never accumulate in /tmp or ~/Pictures/Screenshots.
        let _ = std::fs::remove_file(&path);

        match res {
            Ok(Ok(text)) if !text.trim().is_empty() => {
                if silent {
                    write_clipboard(&text);
                    let preview: String = text.chars().take(60).collect();
                    send_notification("HoverDict OCR", &format!("已复制识别文字\n{preview}"));
                } else {
                    query_in_mini(&app, &text);
                }
            }
            Ok(Ok(_)) => send_notification("HoverDict OCR", "未识别到文字"),
            Ok(Err(e)) => send_notification("HoverDict OCR", &e),
            Err(_) => {}
        }
    });
}

fn handle_action(app: &AppHandle, action: &str, payload: Option<String>) {
    // Normalize hyphens to underscores so both GNOME `--ctl ocr-translate` and internal `ocr_translate` work.
    let norm = action.replace('-', "_");
    match norm.as_str() {
        "toggle_mini" => toggle_mini(app),
        "show_mini" => show_managed_window(app, "mini"),
        "translate_selection" => {
            let app_c = app.clone();
            tauri::async_runtime::spawn(async move {
                let txt = tokio::task::spawn_blocking(|| {
                    let ctx = selection::capture_target_ctx(None);
                    selection::read_selection_or_clipboard(Some(&ctx))
                })
                .await
                .unwrap_or_default();
                if txt.is_empty() {
                    show_managed_window(&app_c, "mini");
                } else {
                    query_in_mini(&app_c, &txt);
                }
            });
        }
        "ocr_translate" => run_ocr_flow(app.clone(), false),
        "ocr_silent" => run_ocr_flow(app.clone(), true),
        "query" => {
            if let Some(t) = payload {
                query_in_mini(app, &t);
            }
        }
        "settings" => show_managed_window(app, "settings"),
        "grant_input_perm" => {
            #[cfg(target_os = "linux")]
            {
                tauri::async_runtime::spawn(async move {
                    let ok = tokio::task::spawn_blocking(|| {
                        let user = std::env::var("USER").unwrap_or_default();
                        if user.is_empty() {
                            return false;
                        }
                        std::process::Command::new("pkexec")
                            .args(["usermod", "-aG", "input", &user])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false)
                    })
                    .await
                    .unwrap_or(false);
                    if ok {
                        send_notification(
                            "HoverDict 权限授权成功",
                            "已将当前用户加入 input 组，请注销并重新登录后悬停取词即可生效",
                        );
                    } else {
                        send_notification(
                            "HoverDict 需要 input 权限",
                            "请手动运行: sudo usermod -aG input $USER 并重新登录",
                        );
                    }
                });
            }
        }
        "quit" => {
            app.state::<AppState>().capturer.stop();
            let _ = std::fs::remove_file(crate::core::config::runtime_socket_path());
            app.exit(0);
        }
        _ => {}
    }
}

// ---- Tauri Commands ----

#[tauri::command]
fn get_theme(state: State<'_, AppState>) -> ThemeInfo {
    let cfg = state.config.lock_safe();
    ThemeInfo {
        dark: resolve_dark(&cfg),
        font_size: cfg.font_size,
    }
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> AppConfig {
    state.config.lock_safe().clone()
}

#[tauri::command]
async fn save_config(
    app: AppHandle,
    state: State<'_, AppState>,
    mut new_cfg: AppConfig,
) -> Result<SaveConfigResponse, String> {
    new_cfg.normalize();
    let conflicts = check_hotkey_conflicts(&new_cfg.hotkeys);
    if !conflicts.is_empty() {
        return Ok(SaveConfigResponse {
            ok: false,
            conflicts,
        });
    }

    {
        let old = state.config.lock_safe();
        if new_cfg.screencast_restore_token.is_empty() {
            new_cfg.screencast_restore_token = old.screencast_restore_token.clone();
        }
        // Always preserve the latest live window geometry (settings UI never edits geometry)
        new_cfg.window_geometry = old.window_geometry.clone();
    }

    let theme_info = ThemeInfo {
        dark: resolve_dark(&new_cfg),
        font_size: new_cfg.font_size,
    };

    {
        let mut lc = state.listener_cfg.lock_safe();
        lc.hotkeys = new_cfg.hotkeys.clone();
        lc.enable_mouse_selection = new_cfg.enable_mouse_selection_popup;
        lc.enable_hover_lookup = new_cfg.enable_hover_lookup;
        lc.hover_modifier = new_cfg.hover_lookup_modifier.clone();
        lc.hover_delay_ms = new_cfg.hover_lookup_delay_ms;
    }
    notify_listener_config_changed();

    let proxy_changed = {
        let old = state.config.lock_safe();
        old.proxy_mode != new_cfg.proxy_mode || old.proxy_url != new_cfg.proxy_url
    };
    let cfg_to_persist = new_cfg.clone();
    let exe_path = state.exe_path.clone();
    if proxy_changed {
        state.engine.update_proxy(&new_cfg.proxy_mode, &new_cfg.proxy_url);
    }
    *state.config.lock_safe() = new_cfg;
    state.engine.clear_cache();

    let _ = tokio::task::spawn_blocking(move || {
        let _ = cfg_to_persist.save();
        if desktop_env() == "gnome" {
            let _ = sync_gnome_hotkeys(&cfg_to_persist.hotkeys, &exe_path);
        }
        sync_autostart(
            cfg_to_persist.auto_start,
            &exe_path,
            cfg_to_persist.start_hidden,
        );
    })
    .await;

    let _ = app.emit("theme-changed", theme_info);
    Ok(SaveConfigResponse {
        ok: true,
        conflicts: Vec::new(),
    })
}

#[tauri::command]
async fn test_service(
    state: State<'_, AppState>,
    service_id: String,
    scfg: ServiceConfig,
) -> Result<TranslationResult, String> {
    let mut cfg = state.config.lock_safe().clone();
    cfg.services.insert(service_id.clone(), scfg);
    let res = state
        .engine
        .translate_one(0, &service_id, &cfg, "hello", "en", "zh-CN", true, |_| {})
        .await;
    Ok(res)
}

#[tauri::command]
async fn start_translate(
    app: AppHandle,
    state: State<'_, AppState>,
    text: String,
    from_lang: String,
    to_lang: String,
    bypass_cache: bool,
) -> Result<QueryMeta, String> {
    let cleaned = text.trim().to_string();
    if cleaned.is_empty() {
        return Err("empty".into());
    }
    let query_id = state.query_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let detected = if from_lang == "auto" || from_lang.is_empty() {
        detect_language(&cleaned).to_string()
    } else {
        from_lang.clone()
    };
    let resolved_to = resolve_target_language(&detected, &to_lang);

    let cfg = state.config.lock_safe().clone();
    let enabled_ids: Vec<String> = cfg
        .service_order
        .iter()
        .filter(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
        .cloned()
        .collect();

    let services_init: Vec<ServiceCardInit> = enabled_ids
        .iter()
        .map(|id| {
            let scfg = cfg.services.get(id).cloned().unwrap_or_default();
            ServiceCardInit {
                service_id: id.clone(),
                service_name: if scfg.name.is_empty() {
                    id.clone()
                } else {
                    scfg.name.clone()
                },
                icon: resolve_service_icon(id, &scfg),
            }
        })
        .collect();

    for sid in enabled_ids {
        let app_c = app.clone();
        let engine = state.engine.clone();
        let cfg_c = cfg.clone();
        let txt_c = cleaned.clone();
        let from_c = from_lang.clone();
        let to_c = resolved_to.clone();

        tauri::async_runtime::spawn(async move {
            let res = engine
                .translate_one(query_id, &sid, &cfg_c, &txt_c, &from_c, &to_c, bypass_cache, |partial| {
                    let _ = app_c.emit_to("mini", "translate-result", partial.clone());
                })
                .await;
            let _ = app_c.emit_to("mini", "translate-result", res);
        });
    }

    Ok(QueryMeta {
        query_id,
        detected_label: lang_label(&detected).into(),
        detected_lang: detected,
        target_label: lang_label(&resolved_to).into(),
        target_lang: resolved_to,
        services: services_init,
    })
}

#[tauri::command]
async fn copy_text(text: String) {
    let _ = tokio::task::spawn_blocking(move || {
        write_clipboard(&text);
    })
    .await;
}

#[tauri::command]
async fn speak_text(
    state: State<'_, AppState>,
    text: String,
    lang: String,
    audio_url: Option<String>,
) -> Result<(), String> {
    speak_toggle(state.engine.http_client(), text, lang, audio_url);
    Ok(())
}

#[tauri::command]
fn trigger_ocr(app: AppHandle) {
    run_ocr_flow(app, false);
}

#[tauri::command]
async fn open_window(app: AppHandle, label: String, query: Option<String>) {
    if let Some(q) = query {
        query_in_mini(&app, &q);
    } else {
        show_managed_window(&app, &label);
    }
}

#[tauri::command]
async fn hide_window(app: AppHandle, label: String) {
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window(&label) {
            let state = app_c.state::<AppState>();
            if label == "mini" {
                hide_mini(&win, &state);
            } else {
                if label == "hover" {
                    state.hover_card_hovered.store(false, Ordering::SeqCst);
                    maybe_stop_tts(&state);
                }
                let _ = win.hide();
            }
        }
    });
}

#[tauri::command]
async fn resize_mini_height(app: AppHandle, height: u32) {
    let clamped = height.clamp(190, 660);
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window("mini") {
            let state = app_c.state::<AppState>();
            if let Ok(cur) = win.inner_size() {
                #[cfg(target_os = "linux")]
                let target_h = clamped;
                #[cfg(not(target_os = "linux"))]
                let target_h = (clamped as f64 * win.scale_factor().unwrap_or(1.0)).round() as u32;
                if (cur.height as i32 - target_h as i32).abs() > 12 {
                    if let Ok(mut t) = state.mini_geom_at.try_lock() {
                        *t = Instant::now();
                    }
                    let _ = win.set_size(PhysicalSize::new(cur.width, target_h));
                }
            }
        }
    });
}

#[tauri::command]
fn set_mini_pinned(state: State<'_, AppState>, pinned: bool) {
    state.mini_pinned.store(pinned, Ordering::SeqCst);
}

#[tauri::command]
fn set_hover_card_hovered(state: State<'_, AppState>, hovered: bool) {
    state.hover_card_hovered.store(hovered, Ordering::SeqCst);
}

#[tauri::command]
async fn get_snip_image(state: State<'_, AppState>) -> Result<String, String> {
    Ok(state
        .snip_data_url
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone())
}

#[tauri::command]
async fn show_snip_window(app: AppHandle) -> Result<(), String> {
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = app_c.get_webview_window("snip") {
            let _ = w.set_fullscreen(true);
            let _ = w.show();
            let _ = w.set_focus();
        }
    });
    Ok(())
}

#[tauri::command]
async fn finish_snip(
    app: AppHandle,
    state: State<'_, AppState>,
    rect: Option<[f64; 4]>,
) -> Result<(), String> {
    if let Some(tx) = state
        .snip_tx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        let _ = tx.send(rect);
    }
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = app_c.get_webview_window("snip") {
            let _ = w.destroy();
        }
    });
    Ok(())
}

#[tauri::command]
fn mark_internal_click(state: State<'_, AppState>, label: String) {
    if let Ok(mut map) = state.internal_clicks.try_lock() {
        map.insert(label, Instant::now());
    }
}

#[tauri::command]
async fn pop_button_clicked(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    {
        let now = Instant::now();
        let mut clicks = state.internal_clicks.lock_safe();
        clicks.insert("pop".into(), now);
        clicks.insert("mini".into(), now);
    }
    let pending = std::mem::replace(
        &mut *state.pending_selection.lock_safe(),
        PendingSelection::None,
    );
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = app_c.get_webview_window("pop") {
            let _ = w.hide();
        }
    });

    let txt = match pending {
        PendingSelection::None => String::new(),
        PendingSelection::Ready { text, at } => {
            if at.elapsed() < PENDING_SELECTION_TTL {
                text
            } else {
                String::new()
            }
        }
        PendingSelection::Deferred { ctx } => {
            if ctx.captured_at.elapsed() >= PENDING_SELECTION_TTL {
                String::new()
            } else {
                // Allow the hidden popup to fully settle so the target app keeps focus
                tokio::time::sleep(Duration::from_millis(25)).await;
                tokio::task::spawn_blocking(move || {
                    selection::read_with_copy_fallback(Some(&ctx)).unwrap_or_default()
                })
                .await
                .unwrap_or_default()
            }
        }
    };

    if !txt.is_empty() {
        // Allow re-selecting the same word again after explicitly translating it
        state.last_primary_text.lock_safe().clear();
        let query = truncate_chars(&txt, MAX_SELECTION_CHARS);
        query_in_mini(&app, &query);
    }
    Ok(())
}

#[tauri::command]
async fn fetch_service_icon(
    state: State<'_, AppState>,
    endpoint: String,
    name: String,
) -> Result<Option<String>, String> {
    let http = state.engine.http_client();
    Ok(crate::services::fetch_service_icon(&http, &endpoint, &name).await)
}

#[tauri::command]
fn get_app_version() -> String {
    crate::core::updater::CURRENT_VERSION.to_string()
}

#[tauri::command]
fn take_just_updated(state: State<'_, AppState>) -> Option<String> {
    state.just_updated_version.lock_safe().take()
}

#[tauri::command]
async fn check_update(
    state: State<'_, AppState>,
) -> Result<crate::core::updater::CheckUpdateResult, String> {
    let http = state.engine.http_client();
    crate::core::updater::check_for_update(&http).await
}

#[tauri::command]
async fn apply_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::core::updater::UpdateStatus, String> {
    let http = state.engine.http_client();
    let res = crate::core::updater::download_and_apply_update(&http, true).await?;
    if res.status == "updating" {
        let app_c = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            app_c.state::<AppState>().capturer.stop();
            let _ = std::fs::remove_file(crate::core::config::runtime_socket_path());
            app_c.exit(0);
        });
    }
    Ok(res)
}

#[tauri::command]
async fn authorize_screencast(app: AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    if let Some(w) = app.get_webview_window("hover") {
        let _ = w.hide();
    }
    match state.capturer.start_portal_session().await {
        Ok(token) => {
            if !token.is_empty() {
                let mut cfg = state.config.lock_safe();
                cfg.screencast_restore_token = token;
                let _ = cfg.save();
            }
            send_notification("HoverDict", "静默截屏授权成功，悬浮取词已就绪");
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

// ---- CLI --ctl mode (<2ms fast IPC) ----
fn try_handle_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--ctl" {
        let action = args[2].as_str();
        let text = if args.len() > 3 {
            Some(args[3..].join(" "))
        } else {
            None
        };
        if action == "quit" {
            return Some(if ipc::send_command("quit", None) { 0 } else { 1 });
        }
        if !ipc::is_instance_running() {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe)
                    .arg("--hidden")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                for _ in 0..40 {
                    std::thread::sleep(Duration::from_millis(80));
                    if ipc::is_instance_running() {
                        break;
                    }
                }
            }
        }
        return Some(if ipc::send_command(action, text.as_deref()) { 0 } else { 1 });
    }
    None
}

fn main() {
    if let Some(code) = try_handle_cli() {
        std::process::exit(code);
    }

    let args: Vec<String> = std::env::args().collect();
    let start_hidden = args.iter().any(|a| a == "--hidden");
    let updated_open_ver: Option<String> = args
        .windows(2)
        .find(|w| w[0] == "--updated")
        .map(|w| w[1].clone());
    let updated_silent_ver: Option<String> = args
        .windows(2)
        .find(|w| w[0] == "--updated-silent")
        .map(|w| w[1].clone());
    let just_updated_any = updated_open_ver.is_some() || updated_silent_ver.is_some();

    if ipc::is_instance_running() {
        let _ = ipc::send_command("show_mini", None);
        return;
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("GDK_BACKEND").is_none() && std::env::var_os("DISPLAY").is_some() {
            std::env::set_var("GDK_BACKEND", "x11");
        }
        if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }

    let cfg = AppConfig::load();
    let auto_update_enabled = cfg.auto_update;
    let start_hidden = start_hidden || cfg.start_hidden;
    let exe_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "hoverdict".into());

    let listener_cfg = Arc::new(Mutex::new(ListenerConfig {
        hotkeys: cfg.hotkeys.clone(),
        enable_mouse_selection: cfg.enable_mouse_selection_popup,
        enable_hover_lookup: cfg.enable_hover_lookup,
        hover_modifier: cfg.hover_lookup_modifier.clone(),
        hover_delay_ms: cfg.hover_lookup_delay_ms,
    }));

    let state = AppState {
        capturer: Arc::new(SilentCapturer::new(cfg.screencast_restore_token.clone())),
        engine: Arc::new(ServiceEngine::new(&cfg.proxy_mode, &cfg.proxy_url)),
        config: Mutex::new(cfg),
        listener_cfg: listener_cfg.clone(),
        query_seq: AtomicU64::new(0),
        hover_seq: AtomicU64::new(0),
        geom_save_gen: AtomicU64::new(0),
        mini_pinned: AtomicBool::new(false),
        hover_card_hovered: AtomicBool::new(false),
        ocr_capturing: AtomicBool::new(false),
        mini_shown_at: Mutex::new(Instant::now() - Duration::from_secs(10)),
        mini_geom_at: Mutex::new(Instant::now() - Duration::from_secs(10)),
        internal_clicks: Mutex::new(HashMap::new()),
        pending_selection: Mutex::new(PendingSelection::None),
        last_primary_text: Mutex::new(String::new()),
        snip_data_url: Mutex::new(String::new()),
        snip_tx: Mutex::new(None),
        just_updated_version: Mutex::new(updated_open_ver.clone()),
        exe_path,
    };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_theme,
            get_config,
            save_config,
            test_service,
            start_translate,
            copy_text,
            speak_text,
            trigger_ocr,
            open_window,
            hide_window,
            resize_mini_height,
            set_mini_pinned,
            set_hover_card_hovered,
            get_snip_image,
            show_snip_window,
            finish_snip,
            mark_internal_click,
            pop_button_clicked,
            fetch_service_icon,
            get_app_version,
            take_just_updated,
            check_update,
            apply_update,
            authorize_screencast,
        ])
        .on_window_event(|win, event| {
            let label = win.label().to_string();
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    if label == "snip" {
                        let st = win.app_handle().state::<AppState>();
                        if let Some(tx) = st
                            .snip_tx
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take()
                        {
                            let _ = tx.send(None);
                        }
                        return;
                    }
                    api.prevent_close();
                    if label == "mini" {
                        let st = win.app_handle().state::<AppState>();
                        if let Some(wv) = win.app_handle().get_webview_window("mini") {
                            hide_mini(&wv, &st);
                            return;
                        }
                    }
                    let _ = win.hide();
                }
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                    if label == "mini" {
                        let st = win.app_handle().state::<AppState>();
                        if let Ok(mut t) = st.mini_geom_at.try_lock() {
                            *t = Instant::now();
                        }
                        if let Some(wv) = win.app_handle().get_webview_window("mini") {
                            save_window_geom(win.app_handle(), &wv, &st, "mini", false);
                        }
                    }
                }
                WindowEvent::Focused(false) => {
                    if label == "mini" {
                        let st = win.app_handle().state::<AppState>();
                        let pinned = st.mini_pinned.load(Ordering::SeqCst);
                        let shown_age = st
                            .mini_shown_at
                            .try_lock()
                            .map(|t| t.elapsed())
                            .unwrap_or_default();
                        let geom_age = st
                            .mini_geom_at
                            .try_lock()
                            .map(|t| t.elapsed())
                            .unwrap_or_default();
                        let auto_hide = st
                            .config
                            .try_lock()
                            .map(|c| c.mini_auto_hide)
                            .unwrap_or(true);
                        if auto_hide
                            && !pinned
                            && shown_age > Duration::from_millis(650)
                            && geom_age > Duration::from_millis(650)
                        {
                            if let Some(wv) = win.app_handle().get_webview_window("mini") {
                                hide_mini(&wv, &st);
                            }
                        }
                    }
                }
                _ => {}
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();

            for lbl in ["pop", "hover"] {
                if let Some(w) = app.get_webview_window(lbl) {
                    configure_popup_window(&w);
                }
            }

            // Streamlined System Tray
            let m_mini = MenuItem::with_id(app, "show_mini", "显示翻译窗口", true, None::<&str>)?;
            let m_sel = MenuItem::with_id(app, "translate_selection", "翻译选中 / 剪贴板", true, None::<&str>)?;
            let m_ocr = MenuItem::with_id(app, "ocr_translate", "OCR 截图翻译", true, None::<&str>)?;
            let m_set = MenuItem::with_id(app, "settings", "设置", true, None::<&str>)?;
            let m_quit = MenuItem::with_id(app, "quit", "退出 HoverDict", true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            #[cfg(target_os = "linux")]
            let menu = if !has_evdev_access() {
                let m_perm = MenuItem::with_id(
                    app,
                    "grant_input_perm",
                    "授权悬停取词权限 (input 组)",
                    true,
                    None::<&str>,
                )?;
                Menu::with_items(
                    app,
                    &[&m_mini, &sep1, &m_sel, &m_ocr, &m_perm, &sep2, &m_set, &m_quit],
                )?
            } else {
                Menu::with_items(app, &[&m_mini, &sep1, &m_sel, &m_ocr, &sep2, &m_set, &m_quit])?
            };
            #[cfg(not(target_os = "linux"))]
            let menu = Menu::with_items(app, &[&m_mini, &sep1, &m_sel, &m_ocr, &sep2, &m_set, &m_quit])?;

            let _tray = TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .menu(&menu)
                .tooltip("HoverDict")
                .on_menu_event(|app, event| {
                    handle_action(app, event.id.as_ref(), None);
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_mini(tray.app_handle());
                    }
                })
                .build(app)?;

            let h_ipc = handle.clone();
            ipc::start_server(move |action, payload| {
                handle_action(&h_ipc, &action, payload);
            });

            let h_ev = handle.clone();
            start_input_listener(listener_cfg, move |ev| {
                let app_c = h_ev.clone();
                match ev {
                    InputAction::Hotkey(act) => handle_action(&app_c, &act, None),
                    InputAction::SelectionGesture {
                        is_multi_click,
                        #[allow(unused_variables)]
                        started_on_text,
                    } => {
                        tauri::async_runtime::spawn(async move {
                            for own in ["mini", "settings"] {
                                if let Some(w) = app_c.get_webview_window(own) {
                                    if w.is_visible().unwrap_or(false)
                                        && w.is_focused().unwrap_or(false)
                                    {
                                        return;
                                    }
                                }
                            }
                            let st = app_c.state::<AppState>();
                            if st.ocr_capturing.load(Ordering::SeqCst) {
                                return;
                            }

                            #[cfg(target_os = "linux")]
                            {
                                // Wait briefly so the target app finishes updating PRIMARY selection
                                // (only runs AFTER mouse-up so dragging is never interrupted).
                                let delay = if is_multi_click { 35 } else { 50 };
                                tokio::time::sleep(Duration::from_millis(delay)).await;

                                let prev_text = st.last_primary_text.lock_safe().clone();

                                // Probe cursor & read PRIMARY selection once in parallel
                                let (text_res, pos_res) = tokio::join!(
                                    tokio::task::spawn_blocking(|| selection::read_passive(None)),
                                    tokio::task::spawn_blocking(probe_exact_cursor),
                                );
                                let mut text = text_res.ok().flatten().unwrap_or_default();
                                // Single lightweight retry if the app hadn't published PRIMARY yet
                                if text.is_empty() || (!prev_text.is_empty() && text == prev_text) {
                                    tokio::time::sleep(Duration::from_millis(65)).await;
                                    if let Ok(Some(next_txt)) =
                                        tokio::task::spawn_blocking(|| selection::read_passive(None))
                                            .await
                                    {
                                        if !next_txt.is_empty() {
                                            text = next_txt;
                                        }
                                    }
                                }
                                if text.is_empty() {
                                    return;
                                }
                                let text = truncate_chars(&text, MAX_SELECTION_CHARS);
                                // Require PRIMARY selection to actually have changed so double-clicking
                                // or dragging on blank space / icons / buttons never pops up 「译」
                                // for a stale previous selection.
                                {
                                    let mut prev = st.last_primary_text.lock_safe();
                                    if *prev == text {
                                        return;
                                    }
                                    *prev = text.clone();
                                }
                                *st.pending_selection.lock_safe() = PendingSelection::Ready {
                                    text,
                                    at: Instant::now(),
                                };
                                if let Ok(Some((x, y, sw, sh))) = pos_res {
                                    let (px, py) =
                                        clamp_pos_for_app(&app_c, x + 4, y + 6, 36, 36, sw, sh);
                                    show_popup_at(&app_c, "pop", px, py);
                                    let _ = app_c.emit_to("pop", "pop-show", ());
                                }
                            }

                            #[cfg(not(target_os = "linux"))]
                            {
                                // Never send Ctrl+C / Cmd+C on drag/selection release!
                                let delay = if is_multi_click { 40 } else { 38 };
                                tokio::time::sleep(Duration::from_millis(delay)).await;

                                if st.ocr_capturing.load(Ordering::SeqCst) {
                                    return;
                                }

                                let (pos, non_text_fg) = tokio::task::spawn_blocking(|| {
                                    (probe_exact_cursor(), selection::is_non_text_foreground())
                                })
                                .await
                                .unwrap_or((None, false));

                                if non_text_fg {
                                    return;
                                }
                                let Some((x, y, sw, sh)) = pos else {
                                    return;
                                };
                                let (ctx, likely_text) = tokio::task::spawn_blocking(move || {
                                    (
                                        selection::capture_target_ctx(Some((x, y))),
                                        selection::is_likely_text_surface(x, y),
                                    )
                                })
                                .await
                                .unwrap_or_else(|_| (TargetCtx::empty(Some((x, y))), false));

                                // Probe OS accessibility selection passively. On double-click, allow
                                // one brief retry in case the app commits word selection ~50-80ms
                                // after mouse-up.
                                let ctx_probe = ctx.clone();
                                let mut passive = tokio::task::spawn_blocking(move || {
                                    selection::read_passive_status(Some(&ctx_probe))
                                })
                                .await
                                .unwrap_or(selection::PassiveSelection::Unavailable);

                                if is_multi_click
                                    && !matches!(passive, selection::PassiveSelection::Selected(_))
                                {
                                    tokio::time::sleep(Duration::from_millis(45)).await;
                                    let ctx_retry = ctx.clone();
                                    passive = tokio::task::spawn_blocking(move || {
                                        selection::read_passive_status(Some(&ctx_retry))
                                    })
                                    .await
                                    .unwrap_or(selection::PassiveSelection::Unavailable);
                                }

                                match passive {
                                    selection::PassiveSelection::Selected(raw_text) => {
                                        let text = truncate_chars(&raw_text, MAX_SELECTION_CHARS);
                                        let mut prev = st.last_primary_text.lock_safe();
                                        if *prev == text
                                            && !started_on_text
                                            && (is_multi_click || !likely_text)
                                        {
                                            return;
                                        }
                                        *prev = text.clone();
                                        drop(prev);
                                        *st.pending_selection.lock_safe() = PendingSelection::Ready {
                                            text,
                                            at: Instant::now(),
                                        };
                                    }
                                    selection::PassiveSelection::Empty => {
                                        // Target app explicitly confirmed nothing is selected
                                        // (e.g. double-clicked blank space, empty line, or non-text).
                                        st.last_primary_text.lock_safe().clear();
                                        return;
                                    }
                                    selection::PassiveSelection::Unavailable => {
                                        // Never pop up on double-click when we cannot confirm text
                                        // was actually selected. For drag-selection, keep deferred
                                        // fallback for terminals/viewers that lack UIA/AX support.
                                        if !is_multi_click && (started_on_text || likely_text) {
                                            *st.pending_selection.lock_safe() =
                                                PendingSelection::Deferred { ctx };
                                        } else {
                                            return;
                                        }
                                    }
                                }

                                let (px, py) =
                                    clamp_pos_for_app(&app_c, x + 4, y + 6, 36, 36, sw, sh);
                                show_popup_at(&app_c, "pop", px, py);
                                let _ = app_c.emit_to("pop", "pop-show", ());
                            }
                        });
                    }
                    InputAction::HoverTrigger => {
                        tauri::async_runtime::spawn(async move {
                            let st = app_c.state::<AppState>();
                            if st.ocr_capturing.load(Ordering::SeqCst) {
                                return;
                            }
                            let is_none_mode = st
                                .config
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .hover_lookup_modifier
                                == "none";

                            let Some((x, y, sw, sh)) = tokio::task::spawn_blocking(probe_exact_cursor)
                                .await
                                .ok()
                                .flatten()
                            else {
                                return;
                            };

                            // In "none" (pure hover) mode:
                            // 1) Never interrupt if the user is actively hovering inside the visible hover card.
                            // 2) Never trigger while hovering over mini/settings windows.
                            // 3) Hide any previous hover card before capturing so it never blocks the next word!
                            if is_none_mode {
                                if st.hover_card_hovered.load(Ordering::SeqCst) {
                                    return;
                                }
                                let over_own = ["mini", "settings"].iter().any(|lbl| {
                                    app_c
                                        .get_webview_window(lbl)
                                        .map(|w| {
                                            if !w.is_visible().unwrap_or(false) {
                                                return false;
                                            }
                                            match (w.outer_position(), w.outer_size()) {
                                                (Ok(pos), Ok(sz)) => {
                                                    #[cfg(target_os = "macos")]
                                                    let sf = w.scale_factor().unwrap_or(1.0).max(0.5);
                                                    #[cfg(not(target_os = "macos"))]
                                                    let sf = 1.0f64;
                                                    let wx = (pos.x as f64 / sf).round() as i32;
                                                    let wy = (pos.y as f64 / sf).round() as i32;
                                                    let ww = (sz.width as f64 / sf).round() as i32;
                                                    let wh = (sz.height as f64 / sf).round() as i32;
                                                    x >= wx
                                                        && x <= wx + ww
                                                        && y >= wy
                                                        && y <= wy + wh
                                                }
                                                _ => false,
                                            }
                                        })
                                        .unwrap_or(false)
                                });
                                if over_own {
                                    return;
                                }
                            }

                            // Always hide any currently visible hover card BEFORE capturing
                            // (in both modifier mode and pure-hover mode) so a previous card
                            // never covers the next word under the cursor!
                            {
                                let (tx_vis, rx_vis) = tokio::sync::oneshot::channel::<bool>();
                                let app_hide = app_c.clone();
                                let _ = app_c.run_on_main_thread(move || {
                                    let mut vis = false;
                                    if let Some(hw) = app_hide.get_webview_window("hover") {
                                        if hw.is_visible().unwrap_or(false) {
                                            vis = true;
                                            let _ = hw.hide();
                                        }
                                    }
                                    let _ = tx_vis.send(vis);
                                });
                                if rx_vis.await.unwrap_or(false) {
                                    tokio::time::sleep(Duration::from_millis(75)).await;
                                }
                            }

                            let gen = st.hover_seq.fetch_add(1, Ordering::SeqCst) + 1;
                            if !is_none_mode {
                                // Immediately reset frontend hover state to cancel any stale hideTimer
                                let _ = app_c.emit_to(
                                    "hover",
                                    "hover-state",
                                    serde_json::json!({"state": "focusing"}),
                                );
                            }

                            let (hx, hy) = clamp_pos_for_app(&app_c, x + 12, y + 18, 320, 180, sw, sh);

                            // On Windows, probe OS UI Automation first for native UI labels
                            // (desktop icons, Explorer items, taskbar/menu/buttons).
                            // Single-word labels return immediately with 100% accuracy and zero OCR latency;
                            // multi-word labels provide context words to correct minor OCR errors.
                            let (uia_res, is_desktop) = tokio::task::spawn_blocking(move || {
                                (
                                    selection::read_hover_uia(x, y),
                                    selection::is_desktop_point(x, y),
                                )
                            })
                            .await
                            .unwrap_or_default();
                            if st.hover_seq.load(Ordering::SeqCst) != gen {
                                return;
                            }

                            let used_uia_direct = uia_res.direct_word.is_some();
                            let word_opt = if let Some(direct_word) = uia_res.direct_word {
                                Some(direct_word)
                            } else {
                                if st.capturer.needs_wayland_auth() {
                                    show_popup_at(&app_c, "hover", hx, hy);
                                    let _ = app_c.emit_to(
                                        "hover",
                                        "hover-state",
                                        serde_json::json!({"state": "need_auth"}),
                                    );
                                    return;
                                }

                                // Capture BEFORE showing the hover card on all platforms so the
                                // card never overlaps descenders (e.g. 'g'/'p'/'y') under the cursor!
                                // Extend downward slightly (90px below cursor) so icon labels below
                                // the cursor graphic are included.
                                let crop_opt = st
                                    .capturer
                                    .capture_region(x - 210, y - 60, 420, 150, sw, sh)
                                    .await;
                                if st.hover_seq.load(Ordering::SeqCst) != gen {
                                    return;
                                }

                                if !is_none_mode {
                                    show_popup_at(&app_c, "hover", hx, hy);
                                    let _ = app_c.emit_to(
                                        "hover",
                                        "hover-state",
                                        serde_json::json!({"state": "focusing"}),
                                    );
                                }

                                if crop_opt.is_none() && st.capturer.needs_wayland_auth() {
                                    if let Ok(mut c) = st.config.lock() {
                                        c.screencast_restore_token.clear();
                                        let _ = c.save();
                                    }
                                    let _ = app_c.emit_to(
                                        "hover",
                                        "hover-state",
                                        serde_json::json!({"state": "need_auth"}),
                                    );
                                    return;
                                }

                                let hints = HoverOcrHints {
                                    is_desktop,
                                    uia_words: uia_res.context_words,
                                };
                                match crop_opt {
                                    Some((crop, ax, ay, sx, sy)) => {
                                        let rx = ((x - ax) as f32 * sx).round() as i32;
                                        let ry = ((y - ay) as f32 * sy).round() as i32;
                                        tokio::task::spawn_blocking(move || {
                                            ocr_word_at_crop_with_hints(&crop, rx, ry, &hints)
                                        })
                                        .await
                                        .ok()
                                        .flatten()
                                    }
                                    None => None,
                                }
                            };
                            if st.hover_seq.load(Ordering::SeqCst) != gen {
                                return;
                            }

                            let Some(word) = word_opt.filter(|w| !w.trim().is_empty()) else {
                                if !is_none_mode {
                                    show_popup_at(&app_c, "hover", hx, hy);
                                    let _ = app_c.emit_to(
                                        "hover",
                                        "hover-state",
                                        serde_json::json!({"state": "miss", "message": "未识别到单词"}),
                                    );
                                } else {
                                    // Ensure no stale "loading" card from a superseded hover stays visible
                                    let app_h = app_c.clone();
                                    let _ = app_c.run_on_main_thread(move || {
                                        if let Some(hw) = app_h.get_webview_window("hover") {
                                            let _ = hw.hide();
                                        }
                                    });
                                }
                                return;
                            };

                            if is_none_mode || used_uia_direct {
                                show_popup_at(&app_c, "hover", hx, hy);
                            }
                            let _ = app_c.emit_to(
                                "hover",
                                "hover-state",
                                serde_json::json!({"state": "loading", "word": word}),
                            );

                            let cfg = st.config.lock_safe().clone();
                            let detected = detect_language(&word);
                            let target = resolve_target_language(detected, "auto");
                            let svc_id = if cfg.hover_service != "auto"
                                && cfg.services.contains_key(&cfg.hover_service)
                            {
                                cfg.hover_service.clone()
                            } else {
                                // Strictly follow the user's configured service_order (first enabled service)
                                cfg.service_order
                                    .iter()
                                    .find(|id| {
                                        cfg.services
                                            .get(*id)
                                            .map(|s| s.enabled)
                                            .unwrap_or(false)
                                    })
                                    .cloned()
                                    .unwrap_or_else(|| "youdao".into())
                            };

                            let mut res = match tokio::time::timeout(
                                Duration::from_millis(4500),
                                st.engine.translate_one(
                                    gen,
                                    &svc_id,
                                    &cfg,
                                    &word,
                                    "auto",
                                    &target,
                                    false,
                                    |_| {},
                                ),
                            )
                            .await
                            {
                                Ok(r) => r,
                                Err(_) => {
                                    let mut r = crate::services::empty_result(&svc_id, &word, &target);
                                    r.query_id = gen;
                                    r.error = Some("查询超时，请重试".into());
                                    r
                                }
                            };

                            // If the primary service timed out or failed on cold start, fall back
                            // once to another enabled service so hover lookup stays responsive.
                            if (res.error.is_some()
                                || (res.translated_text.is_empty() && res.parts.is_empty()))
                                && st.hover_seq.load(Ordering::SeqCst) == gen
                            {
                                let fallback_id = cfg
                                    .service_order
                                    .iter()
                                    .find(|id| {
                                        **id != svc_id
                                            && cfg
                                                .services
                                                .get(*id)
                                                .map(|s| s.enabled)
                                                .unwrap_or(false)
                                    })
                                    .cloned()
                                    .or_else(|| {
                                        if svc_id == "youdao" {
                                            Some("bing_dict".into())
                                        } else {
                                            Some("youdao".into())
                                        }
                                    });
                                if let Some(fb_id) = fallback_id {
                                    if let Ok(fb_res) = tokio::time::timeout(
                                        Duration::from_secs(6),
                                        st.engine.translate_one(
                                            gen,
                                            &fb_id,
                                            &cfg,
                                            &word,
                                            "auto",
                                            &target,
                                            false,
                                            |_| {},
                                        ),
                                    )
                                    .await
                                    {
                                        if fb_res.error.is_none()
                                            && (!fb_res.translated_text.is_empty()
                                                || !fb_res.parts.is_empty())
                                        {
                                            res = fb_res;
                                        }
                                    }
                                }
                            }
                            if st.hover_seq.load(Ordering::SeqCst) != gen {
                                return;
                            }
                            if cfg.hover_auto_speak {
                                let audio_url = res
                                    .phonetics
                                    .iter()
                                    .find(|p| !p.audio_url.is_empty())
                                    .map(|p| p.audio_url.clone());
                                speak_start(
                                    st.engine.http_client(),
                                    word.clone(),
                                    detected.to_string(),
                                    audio_url,
                                );
                            }
                            let _ = app_c.emit_to(
                                "hover",
                                "hover-state",
                                serde_json::json!({"state": "result", "word": word, "result": res}),
                            );
                        });
                    }
                    InputAction::HoverRelease => {
                        let _ = app_c.emit_to("hover", "hover-release", ());
                    }
                    InputAction::OutsideClick => {
                        tauri::async_runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(85)).await;
                            let ptr_pos = tokio::task::spawn_blocking(query_pointer_fast)
                                .await
                                .ok()
                                .flatten();
                            let app_m = app_c.clone();
                            let _ = app_c.run_on_main_thread(move || {
                                let st = app_m.state::<AppState>();
                                let now = Instant::now();
                                let clicks = st
                                    .internal_clicks
                                    .try_lock()
                                    .map(|m| m.clone())
                                    .unwrap_or_default();

                                for label in ["pop", "hover"] {
                                    let recent = clicks
                                        .get(label)
                                        .map(|t| now.duration_since(*t) < Duration::from_millis(220))
                                        .unwrap_or(false);
                                    if !recent {
                                        if let Some(w) = app_m.get_webview_window(label) {
                                            if w.is_visible().unwrap_or(false) {
                                                if label == "hover" {
                                                    st.hover_card_hovered.store(false, Ordering::SeqCst);
                                                    maybe_stop_tts(&st);
                                                }
                                                let _ = w.hide();
                                            }
                                        }
                                    }
                                }

                                let mini_recent = clicks
                                    .get("mini")
                                    .map(|t| now.duration_since(*t) < Duration::from_millis(260))
                                    .unwrap_or(false);
                                let mini_geom_recent = st
                                    .mini_geom_at
                                    .try_lock()
                                    .map(|t| t.elapsed() < Duration::from_millis(450))
                                    .unwrap_or(true);
                                let mini_pinned = st.mini_pinned.load(Ordering::SeqCst);
                                let mini_age = st
                                    .mini_shown_at
                                    .try_lock()
                                    .map(|t| t.elapsed())
                                    .unwrap_or_default();
                                let auto_hide = st
                                    .config
                                    .try_lock()
                                    .map(|c| c.mini_auto_hide)
                                    .unwrap_or(true);
                                if auto_hide
                                    && !mini_pinned
                                    && !mini_recent
                                    && !mini_geom_recent
                                    && mini_age > Duration::from_millis(650)
                                {
                                    if let Some(w) = app_m.get_webview_window("mini") {
                                        if w.is_visible().unwrap_or(false)
                                            && !w.is_focused().unwrap_or(false)
                                        {
                                            let inside_frame = match (
                                                w.outer_position(),
                                                w.outer_size(),
                                                ptr_pos,
                                            ) {
                                                (Ok(pos), Ok(sz), Some((cx, cy))) => {
                                                    #[cfg(target_os = "macos")]
                                                    let sf = w.scale_factor().unwrap_or(1.0).max(0.5);
                                                    #[cfg(not(target_os = "macos"))]
                                                    let sf = 1.0f64;
                                                    let wx = (pos.x as f64 / sf).round() as i32;
                                                    let wy = (pos.y as f64 / sf).round() as i32;
                                                    let ww = (sz.width as f64 / sf).round() as i32;
                                                    let wh = (sz.height as f64 / sf).round() as i32;
                                                    cx >= wx - 16
                                                        && cx <= wx + ww + 16
                                                        && cy >= wy - 44
                                                        && cy <= wy + wh + 16
                                                }
                                                _ => false,
                                            };
                                            if !inside_frame {
                                                hide_mini(&w, &st);
                                            }
                                        }
                                    }
                                }
                            });
                        });
                    }
                    InputAction::Dismiss => {
                        let app_m = app_c.clone();
                        let _ = app_c.run_on_main_thread(move || {
                            app_m
                                .state::<AppState>()
                                .hover_card_hovered
                                .store(false, Ordering::SeqCst);
                            for label in ["pop", "hover"] {
                                if let Some(w) = app_m.get_webview_window(label) {
                                    if w.is_visible().unwrap_or(false) {
                                        let _ = w.hide();
                                    }
                                }
                            }
                        });
                    }
                }
            });

            // Pre-warm initial PRIMARY snapshot (Linux only) + PipeWire ScreenCast silently in background
            let h_pw = handle.clone();
            tauri::async_runtime::spawn(async move {
                #[cfg(target_os = "linux")]
                {
                    let (hotkeys_snap, exe_path_snap) = {
                        let st = h_pw.state::<AppState>();
                        let hk = st.config.lock_safe().hotkeys.clone();
                        (hk, st.exe_path.clone())
                    };
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = sync_gnome_hotkeys(&hotkeys_snap, &exe_path_snap);
                        if !has_evdev_access() {
                            send_notification(
                                "HoverDict 提示",
                                "当前用户无 /dev/input 权限：划词翻译与快捷键已可用；如需悬停取词，请在托盘菜单点击「授权悬停取词权限」",
                            );
                        }
                    })
                    .await;
                }
                #[cfg(target_os = "linux")]
                if let Ok(Some(init_sel)) =
                    tokio::task::spawn_blocking(|| selection::read_passive(None)).await
                {
                    if !init_sel.is_empty() {
                        let st = h_pw.state::<AppState>();
                        let mut prev = st.last_primary_text.lock_safe();
                        if prev.is_empty() {
                            *prev = init_sel;
                        }
                    }
                }
                // Pre-warm DNS + TLS + HTTP/2 connection pool for primary hover/dict services
                // so the very first hover lookup after launch is fast instead of waiting on cold TLS.
                {
                    let st = h_pw.state::<AppState>();
                    let http = st.engine.http_client();
                    let cfg_snap = st.config.lock_safe().clone();
                    let mut warm_urls: Vec<&'static str> = Vec::new();
                    let primary_svc = if cfg_snap.hover_service != "auto" {
                        cfg_snap.hover_service.clone()
                    } else {
                        cfg_snap
                            .service_order
                            .iter()
                            .find(|id| {
                                cfg_snap
                                    .services
                                    .get(*id)
                                    .map(|s| s.enabled)
                                    .unwrap_or(false)
                            })
                            .cloned()
                            .unwrap_or_else(|| "youdao".into())
                    };
                    for svc in [primary_svc.as_str(), "bing_dict", "youdao"] {
                        let url = match svc {
                            "bing_dict" | "bing" => {
                                let ep = cfg_snap
                                    .services
                                    .get(svc)
                                    .map(|s| s.endpoint.as_str())
                                    .unwrap_or("");
                                crate::services::bing::warm_url(ep)
                            }
                            "youdao" => "https://dict.youdao.com/",
                            "google" => "https://translate.googleapis.com/",
                            _ => continue,
                        };
                        if !warm_urls.contains(&url) {
                            warm_urls.push(url);
                        }
                    }
                    for url in warm_urls.into_iter().take(2) {
                        let c = http.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = c
                                .head(url)
                                .timeout(Duration::from_secs(4))
                                .send()
                                .await;
                        });
                    }
                }
                // Pre-warm OCR engines immediately on a blocking thread so fresh-install
                // OCR hotkeys are ready without delay. PipeWire ScreenCast is started
                // lazily on-demand (and auto-stopped after 10s idle) so GNOME never shows
                // a persistent screen-sharing indicator in the background.
                let _ = tokio::task::spawn_blocking(crate::platform::ocr::prewarm_ocr).await;
            });

            // Periodic cache & temp-file janitor (in-memory TTL caches + TTS/tmp disk cleanup)
            let h_janitor = handle.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(JANITOR_INITIAL_DELAY).await;
                let mut ticker = tokio::time::interval(JANITOR_INTERVAL);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    ticker.tick().await;
                    let st = h_janitor.state::<AppState>();
                    st.engine.purge_expired_cache();
                    crate::services::bing::purge_expired_creds().await;
                    st.capturer.purge_stale_frame();
                    {
                        let mut clicks = st.internal_clicks.lock_safe();
                        clicks.retain(|_, ts| ts.elapsed() < INTERNAL_CLICK_TTL);
                    }
                    {
                        let mut pending = st.pending_selection.lock_safe();
                        if pending.is_expired() {
                            *pending = PendingSelection::None;
                        }
                    }
                    let _ = tokio::task::spawn_blocking(|| {
                        purge_tts_disk_cache();
                        purge_temp_files();
                    })
                    .await;
                }
            });

            if let Some(ver) = updated_open_ver.clone() {
                send_notification("HoverDict 更新完成", &format!("已成功更新至 v{ver}"));
                let h_upd = handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    show_managed_window(&h_upd, "settings");
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let _ = h_upd.emit_to("settings", "updated-notice", ver);
                });
            } else if let Some(ver) = updated_silent_ver.clone() {
                send_notification("HoverDict 已自动更新", &format!("当前已是最新版本 v{ver}"));
            } else if auto_update_enabled && !just_updated_any {
                let h_auto = handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(8)).await;
                    let http = h_auto.state::<AppState>().engine.http_client();
                    if let Ok(res) =
                        crate::core::updater::download_and_apply_update(&http, false).await
                    {
                        if res.status == "updating" {
                            tokio::time::sleep(Duration::from_millis(350)).await;
                            h_auto.state::<AppState>().capturer.stop();
                            let _ = std::fs::remove_file(crate::core::config::runtime_socket_path());
                            h_auto.exit(0);
                        }
                    }
                });
            }

            if !start_hidden && updated_open_ver.is_none() {
                show_managed_window(&handle, "mini");
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error running HoverDict");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lang_detect_and_target() {
        assert_eq!(detect_language("Hello world"), "en");
        assert_eq!(detect_language("你好世界"), "zh-CN");
        assert_eq!(detect_language("こんにちは"), "ja");
        assert_eq!(resolve_target_language("en", "auto"), "zh-CN");
        assert_eq!(resolve_target_language("zh-CN", "auto"), "en");
    }

    #[test]
    fn test_hotkey_accel_and_conflict() {
        assert_eq!(
            crate::platform::hotkeys::to_gnome_accel("Ctrl+Alt+Shift+S"),
            "<Control><Alt><Shift>s"
        );
        let mut hk = HashMap::new();
        hk.insert("toggle_mini".into(), "Ctrl+Alt+T".into());
        hk.insert("ocr_translate".into(), "Ctrl+Alt+T".into());
        let conflicts = check_hotkey_conflicts(&hk);
        assert!(conflicts.iter().any(|c| c.contains("重复")));
    }

    #[test]
    fn test_ocr_clean() {
        assert_eq!(crate::platform::ocr::clean_ocr_text("你 好 世 界"), "你好世界");
    }
}
