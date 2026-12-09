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

pub fn clamp_pos_for_app(
    app: &AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    sw: i32,
    sh: i32,
) -> (i32, i32) {
    if let Ok(monitors) = app.available_monitors() {
        if !monitors.is_empty() {
            let mon_bounds = |m: &tauri::Monitor| -> (i32, i32, i32, i32, i32, i32) {
                let p = m.position();
                let s = m.size();
                #[cfg(target_os = "macos")]
                {
                    let sf = m.scale_factor().max(0.5);
                    let mx = (p.x as f64 / sf).round() as i32;
                    let my = (p.y as f64 / sf).round() as i32;
                    let mw = (s.width as f64 / sf).round() as i32;
                    let mh = (s.height as f64 / sf).round() as i32;
                    (mx, my, mw, mh, w, h)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let scale = m.scale_factor().max(0.5);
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

#[cfg(target_os = "linux")]
fn target_monitor_scale(app: &AppHandle, win: &tauri::WebviewWindow, px: i32, py: i32) -> f64 {
    if let Ok(monitors) = app.available_monitors() {
        if let Some(m) = monitors.iter().find(|m| {
            let p = m.position();
            let s = m.size();
            px >= p.x && px < p.x + s.width as i32 && py >= p.y && py < p.y + s.height as i32
        }) {
            return m.scale_factor().max(0.5);
        }
    }
    win.scale_factor().unwrap_or(1.0).max(0.5)
}

pub fn show_popup_at(app: &AppHandle, label: &str, px: i32, py: i32) {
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
                let sf = target_monitor_scale(&app_c, &win, px, py);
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
                            let sf = target_monitor_scale(&app_c3, &win, px, py);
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
                let s = m.size();
                let sf = m.scale_factor().max(0.5);
                let is_primary = primary_pos.map(|pp| pp.x == p.x && pp.y == p.y).unwrap_or(false);
                #[cfg(target_os = "macos")]
                {
                    (
                        (p.x as f64 / sf).round() as i32,
                        (p.y as f64 / sf).round() as i32,
                        (s.width as f64 / sf).round() as i32,
                        (s.height as f64 / sf).round() as i32,
                        1.0,
                        is_primary,
                    )
                }
                #[cfg(not(target_os = "macos"))]
                {
                    (p.x, p.y, s.width as i32, s.height as i32, sf, is_primary)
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

    // Reserve a transparent toolbar gutter above (or below) the text region so the
    // floating action buttons never clip on small regions and never cover original text.
    // On Linux primary monitor, keep the top gutter clear of GNOME's top bar (~36px) so
    // Mutter never clamps the window downward and offsets every translation block!
    let gutter_h = (32.0 * coord_scale).round() as i32;
    let min_win_w = (156.0 * coord_scale).round() as i32;
    let top_safe = if cfg!(target_os = "linux") && is_primary {
        mon_y + (36.0 * coord_scale).round() as i32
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
        if let Some(win) = app_c.get_webview_window("overlay") {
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
                let sf = target_monitor_scale(&app_c, &win, win_x, win_y);
                let lx = (win_x as f64 / sf).round() as i32;
                let ly = (win_y as f64 / sf).round() as i32;
                let lw = ((w as f64 / sf).round() as i32).max(40);
                let lh = ((h as f64 / sf).round() as i32).max(24);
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
                            let sf = target_monitor_scale(&app_c3, &win, win_x, win_y);
                            let lx = (win_x as f64 / sf).round() as i32;
                            let ly = (win_y as f64 / sf).round() as i32;
                            let lw = ((w as f64 / sf).round() as i32).max(40);
                            let lh = ((h as f64 / sf).round() as i32).max(24);
                            gtk_win.resize(lw, lh);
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
    let [x, y, w, h] = geom;
    let cw = w.clamp(240, 2560) as u32;
    let ch = h.clamp(160, 2000) as u32;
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
                    let live_tok = state.capturer.restore_token();
                    let mut cfg_snap = state.config.lock_safe().clone();
                    if !live_tok.is_empty() {
                        cfg_snap.screencast_restore_token = live_tok;
                    }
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
                            let mut cfg_snap = st.config.lock_safe().clone();
                            if !live_tok.is_empty() {
                                cfg_snap.screencast_restore_token = live_tok;
                            }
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
    let (mx, my, mw, mh, pw, ph, pad) = if let Ok(monitors) = app.available_monitors() {
        let mon_bounds = |m: &tauri::Monitor| -> (i32, i32, i32, i32, i32, i32, i32) {
            let p = m.position();
            let s = m.size();
            #[cfg(target_os = "macos")]
            {
                let sf = m.scale_factor().max(0.5);
                let mx = (p.x as f64 / sf).round() as i32;
                let my = (p.y as f64 / sf).round() as i32;
                let mw = (s.width as f64 / sf).round() as i32;
                let mh = (s.height as f64 / sf).round() as i32;
                (mx, my, mw, mh, w, h, 24)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let scale = m.scale_factor().max(0.5);
                let pw = (w as f64 * scale).round() as i32;
                let ph = (h as f64 * scale).round() as i32;
                let pad = (24.0 * scale).round() as i32;
                (p.x, p.y, s.width as i32, s.height as i32, pw, ph, pad)
            }
        };
        monitors
            .iter()
            .find(|m| {
                let (mx, my, mw, mh, _, _, _) = mon_bounds(m);
                cx >= mx && cx < mx + mw && cy >= my && cy < my + mh
            })
            .or_else(|| {
                monitors.iter().min_by_key(|m| {
                    let (mx, my, mw, mh, _, _, _) = mon_bounds(m);
                    let dx = (cx - (mx + mw / 2)) as i64;
                    let dy = (cy - (my + mh / 2)) as i64;
                    dx * dx + dy * dy
                })
            })
            .map(mon_bounds)
            .unwrap_or((0, 0, sw.max(800), sh.max(600), w, h, 24))
    } else {
        (0, 0, sw.max(800), sh.max(600), w, h, 24)
    };

    let min_x = mx + 8;
    let max_x = (mx + mw - pw - 8).max(min_x);
    let min_y = my + 8;
    let max_y = (my + mh - ph - 8).max(min_y);

    // 1. Prefer below cursor (leaves the selected line above completely visible)
    if cy + pad + ph <= my + mh - 8 {
        let px = (cx - pw / 5).clamp(min_x, max_x);
        return (px, cy + pad);
    }
    // 2. Otherwise place above cursor (leaves the selected line below completely visible)
    if cy - pad - ph >= my + 8 {
        let px = (cx - pw / 5).clamp(min_x, max_x);
        return (px, cy - pad - ph);
    }
    // 3. Fallback: side placement (right or left of cursor)
    if cx + pad + pw <= mx + mw - 8 {
        return (cx + pad, (cy - ph / 3).clamp(min_y, max_y));
    }
    if cx - pad - pw >= mx + 8 {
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
                        let sf = win.scale_factor().unwrap_or(1.0).max(0.5);
                        let pw = (w as f64 * sf).round() as u32;
                        let ph = (h as f64 * sf).round() as u32;
                        let _ = win.set_size(PhysicalSize::new(pw, ph));
                        let _ = win.set_position(PhysicalPosition::new(px, py));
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
