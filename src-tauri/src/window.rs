#[cfg(target_os = "linux")]
use gtk::prelude::{GtkWindowExt, WidgetExt};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize};

use crate::core::config::AppConfig;
use crate::core::sync::LockExt;
use crate::platform::cursor::probe_exact_cursor;
use crate::platform::detect_system_dark_mode;
use crate::platform::tts::stop_speaking;
use crate::state::AppState;

pub fn resolve_dark(cfg: &AppConfig) -> bool {
    match cfg.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => detect_system_dark_mode(),
    }
}

/// Normalized monitor bounds & work area in the platform's native window-positioning
/// coordinate space (logical points on macOS, physical pixels on Windows/Linux).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub work_x: i32,
    pub work_y: i32,
    pub work_w: i32,
    pub work_h: i32,
    pub scale: f64,
}

#[inline]
fn platform_coord_scale(scale: f64) -> f64 {
    #[cfg(target_os = "macos")]
    {
        let _ = scale;
        1.0
    }
    #[cfg(not(target_os = "macos"))]
    {
        scale.max(0.5)
    }
}

fn monitor_to_rect(m: &tauri::Monitor) -> MonitorRect {
    let p = m.position();
    let s = m.size();
    let wa = m.work_area();
    let sf = m.scale_factor().max(0.5);
    #[cfg(target_os = "macos")]
    {
        MonitorRect {
            x: (p.x as f64 / sf).round() as i32,
            y: (p.y as f64 / sf).round() as i32,
            w: (s.width as f64 / sf).round() as i32,
            h: (s.height as f64 / sf).round() as i32,
            work_x: (wa.position.x as f64 / sf).round() as i32,
            work_y: (wa.position.y as f64 / sf).round() as i32,
            work_w: (wa.size.width as f64 / sf).round() as i32,
            work_h: (wa.size.height as f64 / sf).round() as i32,
            scale: sf,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        MonitorRect {
            x: p.x,
            y: p.y,
            w: s.width as i32,
            h: s.height as i32,
            work_x: wa.position.x,
            work_y: wa.position.y,
            work_w: wa.size.width as i32,
            work_h: wa.size.height as i32,
            scale: sf,
        }
    }
}

/// Pick the monitor containing `(px, py)`, falling back to the nearest monitor center.
pub fn pick_monitor_rect(monitors: &[MonitorRect], px: i32, py: i32) -> Option<MonitorRect> {
    monitors
        .iter()
        .copied()
        .find(|m| px >= m.x && px < m.x + m.w && py >= m.y && py < m.y + m.h)
        .or_else(|| {
            monitors.iter().copied().min_by_key(|m| {
                let dx = (px - (m.x + m.w / 2)) as i64;
                let dy = (py - (m.y + m.h / 2)) as i64;
                dx * dx + dy * dy
            })
        })
}

/// Clamp a window rectangle of size `(pw, ph)` strictly inside `mon`'s work area with `margin`.
pub fn clamp_rect_to_work_area(
    mon: MonitorRect,
    x: i32,
    y: i32,
    pw: i32,
    ph: i32,
    margin: i32,
) -> (i32, i32) {
    let min_x = mon.work_x + margin;
    let max_x = (mon.work_x + mon.work_w - pw - margin).max(min_x);
    let min_y = mon.work_y + margin;
    let max_y = (mon.work_y + mon.work_h - ph - margin).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

pub fn monitor_rect_at(app: &AppHandle, px: i32, py: i32) -> Option<MonitorRect> {
    let monitors = app.available_monitors().ok()?;
    let rects: Vec<MonitorRect> = monitors.iter().map(monitor_to_rect).collect();
    pick_monitor_rect(&rects, px, py)
}

/// Compute the safe work area `(x, y, w, h, scale_factor)` of a monitor in the
/// platform's native window-positioning coordinate space (logical points on macOS,
/// physical pixels on Windows/Linux).
fn monitor_work_area_coords(m: &tauri::Monitor) -> (i32, i32, i32, i32, f64) {
    let r = monitor_to_rect(m);
    (r.work_x, r.work_y, r.work_w, r.work_h, r.scale)
}

/// Return the DPI scale factor of the monitor containing `(px, py)` (in platform
/// positioning coordinates: logical points on macOS, physical pixels on Windows/Linux).
pub fn monitor_scale_at(app: &AppHandle, px: i32, py: i32) -> f64 {
    monitor_rect_at(app, px, py).map(|m| m.scale).unwrap_or(1.0)
}

/// Map a physical screen rectangle `(px, py, pw, ph)` into GDK global logical coordinates
/// accurately even on mixed-DPI multi-monitor Linux setups (where `px / sf` is wrong).
#[cfg(target_os = "linux")]
pub fn phys_to_gdk_logical(
    app: &AppHandle,
    px: i32,
    py: i32,
    pw: i32,
    ph: i32,
) -> (i32, i32, i32, i32) {
    use gdk::prelude::MonitorExt;

    let cx = px + pw / 2;
    let cy = py + ph / 2;
    let mon_info = app.available_monitors().ok().and_then(|monitors| {
        monitors
            .iter()
            .find(|m| {
                let p = m.position();
                let s = m.size();
                cx >= p.x && cx < p.x + s.width as i32 && cy >= p.y && cy < p.y + s.height as i32
            })
            .or_else(|| {
                monitors.iter().min_by_key(|m| {
                    let p = m.position();
                    let s = m.size();
                    let dx = (cx - (p.x + s.width as i32 / 2)) as i64;
                    let dy = (cy - (p.y + s.height as i32 / 2)) as i64;
                    dx * dx + dy * dy
                })
            })
            .map(|m| (*m.position(), *m.size(), m.scale_factor().max(0.5)))
    });

    if let Some((mp, ms, sf)) = mon_info {
        let lw = ((pw as f64 / sf).round() as i32).max(1);
        let lh = ((ph as f64 / sf).round() as i32).max(1);
        if let Some(display) = gdk::Display::default() {
            let n = display.n_monitors();
            let target_lw = (ms.width as f64 / sf).round() as i32;
            let target_lh = (ms.height as f64 / sf).round() as i32;
            let mut best_geo: Option<(i64, i32, i32)> = None;
            for i in 0..n {
                if let Some(gm) = display.monitor(i) {
                    let geo = gm.geometry();
                    let gsf = gm.scale_factor().max(1) as f64;
                    // Match GDK monitor by logical size and closest origin
                    let d_size = (geo.width() - target_lw).abs() as i64
                        + (geo.height() - target_lh).abs() as i64;
                    let d_scale = ((gsf - sf).abs() * 100.0).round() as i64;
                    let d_pos = (geo.x() - (mp.x as f64 / sf).round() as i32).abs() as i64
                        + (geo.y() - (mp.y as f64 / sf).round() as i32).abs() as i64;
                    let score = d_size * 8 + d_scale * 4 + d_pos;
                    if best_geo.map(|b| score < b.0).unwrap_or(true) {
                        best_geo = Some((score, geo.x(), geo.y()));
                    }
                }
            }
            if let Some((_, gx, gy)) = best_geo {
                let lx = gx + ((px - mp.x) as f64 / sf).round() as i32;
                let ly = gy + ((py - mp.y) as f64 / sf).round() as i32;
                return (lx, ly, lw, lh);
            }
        }
        let lx = (px as f64 / sf).round() as i32;
        let ly = (py as f64 / sf).round() as i32;
        return (lx, ly, lw, lh);
    }

    (px, py, pw.max(1), ph.max(1))
}

pub fn clamp_pos_for_app(
    app: &AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    sw: i32,
    sh: i32,
) -> (i32, i32) {
    if let Some(mon) = monitor_rect_at(app, x, y) {
        let cs = platform_coord_scale(mon.scale);
        let pw = (w as f64 * cs).round() as i32;
        let ph = (h as f64 * cs).round() as i32;
        let margin = (8.0 * cs).round() as i32;
        return clamp_rect_to_work_area(mon, x, y, pw, ph, margin);
    }
    clamp_pos(x, y, w, h, sw, sh)
}

pub fn clamp_pos(x: i32, y: i32, w: i32, h: i32, sw: i32, sh: i32) -> (i32, i32) {
    let nx = x.clamp(8, (sw - w - 8).max(8));
    let ny = y.clamp(8, (sh - h - 8).max(8));
    (nx, ny)
}

pub fn configure_popup_window(win: &tauri::WebviewWindow) {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let is_overlay = win.label() == "overlay";
    #[cfg(target_os = "linux")]
    if let Ok(gtk_win) = win.gtk_window() {
        gtk_win.set_decorated(false);
        // Overlay accepts focus so pressing Space/Esc is captured cleanly without scrolling the background app.
        gtk_win.set_accept_focus(is_overlay);
        gtk_win.set_skip_taskbar_hint(true);
        gtk_win.set_skip_pager_hint(true);
        gtk_win.set_keep_above(true);
        gtk_win.set_type_hint(if is_overlay {
            gdk::WindowTypeHint::Normal
        } else {
            gdk::WindowTypeHint::Tooltip
        });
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
                let extra = if is_overlay {
                    WS_EX_TOOLWINDOW as isize
                } else {
                    (WS_EX_NOACTIVATE as isize) | (WS_EX_TOOLWINDOW as isize)
                };
                SetWindowLongPtrW(raw, GWL_EXSTYLE, ex | extra);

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

/// On Windows, bind crisp native 16x16 (`ICON_SMALL`) and 32x32 (`ICON_BIG`) icons
/// from the EXE's embedded `icon.ico` resource (ID 32512) so Task Manager's child-window
/// row and title bar never render a garbled downscaled 512x512 PNG HICON.
pub fn apply_native_win_icon(win: &tauri::WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Ok(hwnd) = win.hwnd() {
            use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON,
                LR_SHARED, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
            };
            unsafe {
                let hinst = GetModuleHandleW(std::ptr::null());
                // Standard winres/tauri-build resource ID for the application icon is 32512.
                let res_id = 32512usize as *const u16;
                let sm_w = GetSystemMetrics(SM_CXSMICON).max(16);
                let sm_h = GetSystemMetrics(SM_CYSMICON).max(16);
                let bg_w = GetSystemMetrics(SM_CXICON).max(32);
                let bg_h = GetSystemMetrics(SM_CYICON).max(32);
                let h_small = LoadImageW(hinst, res_id, IMAGE_ICON, sm_w, sm_h, LR_SHARED);
                let h_big = LoadImageW(hinst, res_id, IMAGE_ICON, bg_w, bg_h, LR_SHARED);
                let raw = hwnd.0 as windows_sys::Win32::Foundation::HWND;
                if !h_small.is_null() {
                    SendMessageW(raw, WM_SETICON, ICON_SMALL as usize, h_small as isize);
                }
                if !h_big.is_null() {
                    SendMessageW(raw, WM_SETICON, ICON_BIG as usize, h_big as isize);
                }
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = win;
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
        state.overlay_pinned.store(false, Ordering::SeqCst);
        *state.latest_overlay_state.lock_safe() = None;
        state.latest_overlay_blocks.lock_safe().clear();
    } else if label == "hover" {
        state.hover_card_hovered.store(false, Ordering::SeqCst);
        *state.latest_hover_state.lock_safe() = None;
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
    *state.latest_hover_state.lock_safe() = Some(payload.clone());
    let _ = app.emit_to("hover", "hover-state", payload);
}

pub fn emit_overlay_state(app: &AppHandle, payload: serde_json::Value) {
    let state = app.state::<AppState>();
    *state.latest_overlay_state.lock_safe() = Some(payload.clone());
    state.latest_overlay_blocks.lock_safe().clear();
    let _ = app.emit_to("overlay", "overlay-state", payload);
}

pub fn emit_overlay_block_update(app: &AppHandle, payload: serde_json::Value) {
    let state = app.state::<AppState>();
    state.latest_overlay_blocks.lock_safe().push(payload.clone());
    let _ = app.emit_to("overlay", "overlay-block-update", payload);
}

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
                let is_primary = primary_pos.map(|pp| pp.x == p.x && pp.y == p.y).unwrap_or(false);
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

#[cfg(target_os = "linux")]
fn force_activate_overlay_linux(gtk_win: &gtk::ApplicationWindow) {
    use gtk::glib::translate::ToGlibPtr;
    use std::ffi::{c_char, c_int, c_long, c_ulong, c_void};
    use std::sync::OnceLock;

    gtk_win.present();
    let Some(gdk_win) = gtk_win.window() else {
        return;
    };

    type GdkX11GetXidFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;
    type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type XCloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XDefaultRootFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;
    type XInternAtomFn = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_ulong;
    type XSendEventFn =
        unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_long, *mut c_void) -> c_int;
    type XSetInputFocusFn = unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_ulong) -> c_int;
    type XFlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;

    struct X11ActivateApi {
        get_xid: GdkX11GetXidFn,
        open_dpy: XOpenDisplayFn,
        close_dpy: XCloseDisplayFn,
        def_root: XDefaultRootFn,
        intern_atom: XInternAtomFn,
        send_event: XSendEventFn,
        set_focus: XSetInputFocusFn,
        flush: XFlushFn,
    }
    unsafe impl Send for X11ActivateApi {}
    unsafe impl Sync for X11ActivateApi {}

    static API: OnceLock<Option<X11ActivateApi>> = OnceLock::new();
    let Some(api) = API
        .get_or_init(|| unsafe {
            let gdk_lib = libc::dlopen(c"libgdk-3.so.0".as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
            let x11_lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY);
            if gdk_lib.is_null() || x11_lib.is_null() {
                return None;
            }
            let sym = |lib: *mut c_void, name: &std::ffi::CStr| -> Option<*mut c_void> {
                let p = libc::dlsym(lib, name.as_ptr());
                (!p.is_null()).then_some(p)
            };
            Some(X11ActivateApi {
                get_xid: std::mem::transmute::<*mut c_void, GdkX11GetXidFn>(sym(
                    gdk_lib,
                    c"gdk_x11_window_get_xid",
                )?),
                open_dpy: std::mem::transmute::<*mut c_void, XOpenDisplayFn>(sym(
                    x11_lib,
                    c"XOpenDisplay",
                )?),
                close_dpy: std::mem::transmute::<*mut c_void, XCloseDisplayFn>(sym(
                    x11_lib,
                    c"XCloseDisplay",
                )?),
                def_root: std::mem::transmute::<*mut c_void, XDefaultRootFn>(sym(
                    x11_lib,
                    c"XDefaultRootWindow",
                )?),
                intern_atom: std::mem::transmute::<*mut c_void, XInternAtomFn>(sym(
                    x11_lib,
                    c"XInternAtom",
                )?),
                send_event: std::mem::transmute::<*mut c_void, XSendEventFn>(sym(
                    x11_lib,
                    c"XSendEvent",
                )?),
                set_focus: std::mem::transmute::<*mut c_void, XSetInputFocusFn>(sym(
                    x11_lib,
                    c"XSetInputFocus",
                )?),
                flush: std::mem::transmute::<*mut c_void, XFlushFn>(sym(x11_lib, c"XFlush")?),
            })
        })
        .as_ref()
    else {
        return;
    };

    #[repr(C)]
    struct XClientMessageEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: *mut c_void,
        window: c_ulong,
        message_type: c_ulong,
        format: c_int,
        data: [c_long; 5],
    }

    unsafe {
        let gdk_ptr: *mut gdk::ffi::GdkWindow = gdk_win.to_glib_none().0;
        let xid = (api.get_xid)(gdk_ptr as *mut c_void);
        if xid == 0 {
            return;
        }
        let dpy = (api.open_dpy)(std::ptr::null());
        if dpy.is_null() {
            return;
        }
        let root = (api.def_root)(dpy);
        let active_atom = (api.intern_atom)(dpy, c"_NET_ACTIVE_WINDOW".as_ptr(), 0);
        // Send _NET_ACTIVE_WINDOW with source_indication = 2 (pager) so Mutter/EWMH
        // transfers keyboard focus to the overlay instead of blocking it as focus-stealing.
        let mut ev = XClientMessageEvent {
            ev_type: 33, // ClientMessage
            serial: 0,
            send_event: 1,
            display: dpy,
            window: xid,
            message_type: active_atom,
            format: 32,
            data: [2, 0, 0, 0, 0],
        };
        const SUBSTRUCTURE_NOTIFY_MASK: c_long = 1 << 19;
        const SUBSTRUCTURE_REDIRECT_MASK: c_long = 1 << 20;
        (api.send_event)(
            dpy,
            root,
            0,
            SUBSTRUCTURE_NOTIFY_MASK | SUBSTRUCTURE_REDIRECT_MASK,
            &mut ev as *mut XClientMessageEvent as *mut c_void,
        );
        // RevertToParent = 2, CurrentTime = 0
        (api.set_focus)(dpy, xid, 2, 0);
        (api.flush)(dpy);
        (api.close_dpy)(dpy);
    }
}

#[cfg(target_os = "windows")]
fn force_activate_overlay_windows(win: &tauri::WebviewWindow) {
    if let Ok(hwnd) = win.hwnd() {
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
        };
        unsafe {
            let raw = hwnd.0 as windows_sys::Win32::Foundation::HWND;
            let fg = GetForegroundWindow();
            let fg_tid = if fg.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, std::ptr::null_mut())
            };
            let cur_tid = GetCurrentThreadId();
            let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(fg_tid, cur_tid, 1) != 0;
            let _ = BringWindowToTop(raw);
            let _ = SetForegroundWindow(raw);
            let _ = SetFocus(raw);
            if attached {
                let _ = AttachThreadInput(fg_tid, cur_tid, 0);
            }
        }
    }
}

pub fn show_overlay_rect(app: &AppHandle, rx: i32, ry: i32, rw: i32, rh: i32) -> OverlayLayout {
    if let Ok(mut clicks) = app.state::<AppState>().internal_clicks.try_lock() {
        clicks.insert("overlay".to_string(), Instant::now());
    }
    let cw = rw.clamp(40, 7680);
    let ch = rh.clamp(24, 4320);
    let (mon_x, mon_y, mon_w, mon_h, coord_scale, is_primary) =
        overlay_monitor_bounds(app, rx + cw / 2, ry + ch / 2);

    // Clamp content box strictly inside the resolved target monitor so overlays near
    // secondary-monitor edges never spill off-screen or back onto the primary monitor.
    let rx = rx.clamp(mon_x, (mon_x + mon_w - cw).max(mon_x));
    let ry = ry.clamp(mon_y, (mon_y + mon_h - ch).max(mon_y));

    // Reserve a transparent toolbar gutter above (or below) the text region so the
    // floating action buttons never clip on small regions and never cover original text.
    // `mon_x/y/w/h` already come from `Monitor::work_area()`, keeping the gutter clear
    // of GNOME/KDE panels, macOS menu bar / notch, and Windows taskbar.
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

    let ov_seq = app.state::<AppState>().overlay_seq.load(Ordering::SeqCst);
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
                // Set position BEFORE size so Windows/Linux resolves the target monitor's DPI first.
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
                if app_c3.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != ov_seq {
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

pub fn apply_geometry(win: &tauri::WebviewWindow, geom: [i32; 4]) {
    let [mut x, mut y, w, h] = geom;
    let cw = w.clamp(240, 2560) as u32;
    let ch = h.clamp(160, 2000) as u32;
    // Validate saved geometry against currently connected monitors so disconnecting
    // an external display never leaves the window stranded off-screen.
    if let Ok(monitors) = win.app_handle().available_monitors() {
        if !monitors.is_empty() {
            let visible_on_any = monitors.iter().any(|m| {
                let p = m.position();
                let s = m.size();
                let ix0 = x.max(p.x);
                let iy0 = y.max(p.y);
                let ix1 = (x + cw as i32).min(p.x + s.width as i32);
                let iy1 = (y + ch as i32).min(p.y + s.height as i32);
                (ix1 - ix0) >= 80 && (iy1 - iy0) >= 40
            });
            if !visible_on_any {
                if let Some(m) = win
                    .app_handle()
                    .primary_monitor()
                    .ok()
                    .flatten()
                    .or_else(|| monitors.into_iter().next())
                {
                    let wa = m.work_area();
                    let min_x = wa.position.x + 8;
                    let max_x = (wa.position.x + wa.size.width as i32 - cw as i32 - 8).max(min_x);
                    let min_y = wa.position.y + 8;
                    let max_y = (wa.position.y + wa.size.height as i32 - ch as i32 - 8).max(min_y);
                    x = x.clamp(min_x, max_x);
                    y = y.clamp(min_y, max_y);
                }
            }
        }
    }
    let _ = win.set_position(PhysicalPosition::new(x, y));
    let _ = win.set_size(PhysicalSize::new(cw, ch));
}

pub fn save_window_geom(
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
                    let mut next = (**cfg).clone();
                    next.window_geometry.insert(key.to_string(), geom);
                    *cfg = std::sync::Arc::new(next);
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
                    let live_tok = state.capturer.restore_token();
                    let cfg_snap = if !live_tok.is_empty() {
                        state.update_config(|c| c.screencast_restore_token = live_tok)
                    } else {
                        state.config_snapshot()
                    };
                    tauri::async_runtime::spawn_blocking(move || {
                        let _ = cfg_snap.save();
                    });
                } else {
                    let app_c = app.clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let st = app_c.state::<AppState>();
                        if st.geom_save_gen.load(Ordering::SeqCst) == gen {
                            let live_tok = st.capturer.restore_token();
                            let cfg_snap = if !live_tok.is_empty() {
                                st.update_config(|c| c.screencast_restore_token = live_tok)
                            } else {
                                st.config_snapshot()
                            };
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

/// Place a popup/window of logical size `(w, h)` near cursor `(cx, cy)` without occluding
/// the text directly under the cursor: prefers below, then above, then right/left, clamped
/// strictly inside the active monitor bounds.
pub fn place_avoiding_cursor(
    app: &AppHandle,
    cx: i32,
    cy: i32,
    w: i32,
    h: i32,
    sw: i32,
    sh: i32,
) -> (i32, i32) {
    let (mx, my, mw, mh, pw, ph, pad, margin) = if let Some(mon) = monitor_rect_at(app, cx, cy) {
        let cs = platform_coord_scale(mon.scale);
        (
            mon.work_x,
            mon.work_y,
            mon.work_w,
            mon.work_h,
            (w as f64 * cs).round() as i32,
            (h as f64 * cs).round() as i32,
            (24.0 * cs).round() as i32,
            (8.0 * cs).round() as i32,
        )
    } else {
        (0, 0, sw.max(800), sh.max(600), w, h, 24, 8)
    };

    let min_x = mx + margin;
    let max_x = (mx + mw - pw - margin).max(min_x);
    let min_y = my + margin;
    let max_y = (my + mh - ph - margin).max(min_y);

    // 1. Prefer below cursor (leaves the selected line above completely visible)
    if cy + pad + ph <= my + mh - margin {
        let px = (cx - pw / 5).clamp(min_x, max_x);
        return (px, cy + pad);
    }
    // 2. Otherwise place above cursor (leaves the selected line below completely visible)
    if cy - pad - ph >= my + margin {
        let px = (cx - pw / 5).clamp(min_x, max_x);
        return (px, cy - pad - ph);
    }
    // 3. Fallback: side placement (right or left of cursor)
    if cx + pad + pw <= mx + mw - margin {
        return (cx + pad, (cy - ph / 3).clamp(min_y, max_y));
    }
    if cx - pad - pw >= mx + margin {
        return (cx - pad - pw, (cy - ph / 3).clamp(min_y, max_y));
    }
    ((cx + pad).clamp(min_x, max_x), (cy + pad).clamp(min_y, max_y))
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
            if lbl == "mini" {
                if let Some((cx, cy, sw, sh)) = cursor_opt {
                    // Compact initial size so we never cover surrounding text;
                    // the frontend auto-fits height smoothly to show full details.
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
                        // Move to the target monitor first so DPI resolves before sizing,
                        // and use the target monitor's scale factor (not the old screen's).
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

pub fn query_in_mini(app: &AppHandle, text: &str) {
    show_managed_window(app, "mini");
    let _ = app.emit_to("mini", "set-query", text.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_geometry_handles_negative_and_mixed_dpi_monitors() {
        let left = MonitorRect {
            x: -1920,
            y: 0,
            w: 1920,
            h: 1080,
            work_x: -1920,
            work_y: 0,
            work_w: 1920,
            work_h: 1040,
            scale: 1.0,
        };
        let primary = MonitorRect {
            x: 0,
            y: 0,
            w: 3840,
            h: 2160,
            work_x: 0,
            work_y: 0,
            work_w: 3840,
            work_h: 2080,
            scale: 2.0,
        };
        let mons = [left, primary];

        assert_eq!(pick_monitor_rect(&mons, -500, 300), Some(left));
        assert_eq!(pick_monitor_rect(&mons, 1200, 900), Some(primary));
        // Off-screen point to the left snaps to left monitor rather than primary
        assert_eq!(pick_monitor_rect(&mons, -2100, 500), Some(left));

        // Clamping preserves negative coordinates on left secondary monitor
        let (cx, cy) = clamp_rect_to_work_area(left, -1950, 1020, 300, 120, 8);
        assert_eq!(cx, -1912);
        assert_eq!(cy, 1040 - 120 - 8);
    }
}
