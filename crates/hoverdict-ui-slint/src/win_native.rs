//! Cross-platform native window hooks via Slint's `WinitWindowAccessor` + `raw-window-handle`.
//! Preserves Windows Win32/DWM, Linux X11/XWayland, and macOS floating window behavior
//! without any Tauri or GTK3 dependency.

use hoverdict_core::geometry::MonitorRect;
use slint::winit_030::{winit, WinitWindowAccessor};

pub fn apply_native_win_icon(win: &slint::Window) {
    #[cfg(target_os = "windows")]
    {
        let _ = win.with_winit_window(|w| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(wh) = w.window_handle() {
                if let RawWindowHandle::Win32(h) = wh.as_raw() {
                    let raw = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
                    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        GetSystemMetrics, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL,
                        IMAGE_ICON, LR_SHARED, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
                        WM_SETICON,
                    };
                    unsafe {
                        let hinst = GetModuleHandleW(std::ptr::null());
                        let res_id = 32512usize as *const u16;
                        let sm_w = GetSystemMetrics(SM_CXSMICON).max(16);
                        let sm_h = GetSystemMetrics(SM_CYSMICON).max(16);
                        let bg_w = GetSystemMetrics(SM_CXICON).max(32);
                        let bg_h = GetSystemMetrics(SM_CYICON).max(32);
                        let h_small = LoadImageW(hinst, res_id, IMAGE_ICON, sm_w, sm_h, LR_SHARED);
                        let h_big = LoadImageW(hinst, res_id, IMAGE_ICON, bg_w, bg_h, LR_SHARED);
                        if !h_small.is_null() {
                            SendMessageW(raw, WM_SETICON, ICON_SMALL as usize, h_small as isize);
                        }
                        if !h_big.is_null() {
                            SendMessageW(raw, WM_SETICON, ICON_BIG as usize, h_big as isize);
                        }
                    }
                }
            }
        });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = win;
}

pub fn configure_popup_window(win: &slint::Window, is_overlay: bool) {
    let _ = win.with_winit_window(|w| {
        w.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
        w.set_decorations(false);

        #[cfg(target_os = "windows")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            use winit::platform::windows::WindowExtWindows;
            w.set_skip_taskbar(true);
            if let Ok(wh) = w.window_handle() {
                if let RawWindowHandle::Win32(h) = wh.as_raw() {
                    let raw = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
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
                        let style = GetWindowLongPtrW(raw, GWL_STYLE);
                        let strip =
                            (WS_BORDER | WS_THICKFRAME | WS_DLGFRAME | WS_CAPTION) as isize;
                        SetWindowLongPtrW(raw, GWL_STYLE, style & !strip);

                        let ex = GetWindowLongPtrW(raw, GWL_EXSTYLE);
                        let extra = if is_overlay {
                            WS_EX_TOOLWINDOW as isize
                        } else {
                            (WS_EX_NOACTIVATE as isize) | (WS_EX_TOOLWINDOW as isize)
                        };
                        SetWindowLongPtrW(raw, GWL_EXSTYLE, ex | extra);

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
            }
        }

        #[cfg(target_os = "linux")]
        {
            configure_popup_x11(w, is_overlay);
        }

        #[cfg(target_os = "macos")]
        {
            let _ = is_overlay;
        }
    });
}

pub fn force_activate_overlay(win: &slint::Window) {
    let _ = win.with_winit_window(|w| {
        #[cfg(target_os = "windows")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(wh) = w.window_handle() {
                if let RawWindowHandle::Win32(h) = wh.as_raw() {
                    let raw = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
                    use windows_sys::Win32::System::Threading::{
                        AttachThreadInput, GetCurrentThreadId,
                    };
                    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
                        SetForegroundWindow,
                    };
                    unsafe {
                        let fg = GetForegroundWindow();
                        let fg_tid = if fg.is_null() {
                            0
                        } else {
                            GetWindowThreadProcessId(fg, std::ptr::null_mut())
                        };
                        let cur_tid = GetCurrentThreadId();
                        let attached = fg_tid != 0
                            && fg_tid != cur_tid
                            && AttachThreadInput(fg_tid, cur_tid, 1) != 0;
                        let _ = BringWindowToTop(raw);
                        let _ = SetForegroundWindow(raw);
                        let _ = SetFocus(raw);
                        if attached {
                            let _ = AttachThreadInput(fg_tid, cur_tid, 0);
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            force_activate_x11(w);
        }
        w.focus_window();
    });
}

pub fn set_window_pos_and_size_phys(
    win: &slint::Window,
    x: i32,
    y: i32,
    w: Option<u32>,
    h: Option<u32>,
) {
    let _ = win.with_winit_window(|ww| {
        #[cfg(target_os = "macos")]
        {
            ww.set_outer_position(winit::dpi::LogicalPosition::new(x as f64, y as f64));
            if let (Some(sw), Some(sh)) = (w, h) {
                let _ = ww.request_inner_size(winit::dpi::LogicalSize::new(sw as f64, sh as f64));
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            ww.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
            if let (Some(sw), Some(sh)) = (w, h) {
                let _ = ww.request_inner_size(winit::dpi::PhysicalSize::new(sw, sh));
            }
        }
    });
}

pub fn set_window_logical_size(win: &slint::Window, w: f64, h: f64) {
    let _ = win.with_winit_window(|ww| {
        let _ = ww.request_inner_size(winit::dpi::LogicalSize::new(w, h));
    });
}

pub fn read_window_outer_rect(win: &slint::Window) -> Option<(i32, i32, i32, i32, f64)> {
    let mut out = None;
    let _ = win.with_winit_window(|ww| {
        if let Ok(pos) = ww.outer_position() {
            let sz = ww.outer_size();
            let sf = ww.scale_factor().max(0.5);
            #[cfg(target_os = "macos")]
            {
                out = Some((
                    (pos.x as f64 / sf).round() as i32,
                    (pos.y as f64 / sf).round() as i32,
                    (sz.width as f64 / sf).round() as i32,
                    (sz.height as f64 / sf).round() as i32,
                    sf,
                ));
            }
            #[cfg(not(target_os = "macos"))]
            {
                out = Some((pos.x, pos.y, sz.width as i32, sz.height as i32, sf));
            }
        }
    });
    out
}

pub fn read_window_inner_geom(win: &slint::Window) -> Option<[i32; 4]> {
    let mut out = None;
    let _ = win.with_winit_window(|ww| {
        if let Ok(pos) = ww.outer_position() {
            let sz = ww.inner_size();
            out = Some([pos.x, pos.y, sz.width as i32, sz.height as i32]);
        }
    });
    out
}

pub fn read_available_monitors(win: &slint::Window) -> Vec<MonitorRect> {
    let mut result = Vec::new();
    let _ = win.with_winit_window(|ww| {
        let primary_pos = ww.primary_monitor().map(|m| m.position());
        for m in ww.available_monitors() {
            let p = m.position();
            let s = m.size();
            let sf = m.scale_factor().max(0.5);
            let is_primary = primary_pos.map(|pp| pp == p).unwrap_or(false);
            let (wx, wy, ww_i, wh_i) = query_work_area(p.x, p.y, s.width as i32, s.height as i32);
            #[cfg(target_os = "macos")]
            {
                result.push(MonitorRect {
                    x: (p.x as f64 / sf).round() as i32,
                    y: (p.y as f64 / sf).round() as i32,
                    w: (s.width as f64 / sf).round() as i32,
                    h: (s.height as f64 / sf).round() as i32,
                    work_x: (wx as f64 / sf).round() as i32,
                    work_y: (wy as f64 / sf).round() as i32,
                    work_w: (ww_i as f64 / sf).round() as i32,
                    work_h: (wh_i as f64 / sf).round() as i32,
                    scale: sf,
                    is_primary,
                });
            }
            #[cfg(not(target_os = "macos"))]
            {
                result.push(MonitorRect {
                    x: p.x,
                    y: p.y,
                    w: s.width as i32,
                    h: s.height as i32,
                    work_x: wx,
                    work_y: wy,
                    work_w: ww_i,
                    work_h: wh_i,
                    scale: sf,
                    is_primary,
                });
            }
        }
    });
    result
}

#[cfg(target_os = "windows")]
fn query_work_area(mx: i32, my: i32, mw: i32, mh: i32) -> (i32, i32, i32, i32) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    unsafe {
        let pt = POINT {
            x: mx + mw / 2,
            y: my + mh / 2,
        };
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !hmon.is_null() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                rcMonitor: RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                rcWork: RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                dwFlags: 0,
            };
            if GetMonitorInfoW(hmon, &mut info) != 0 {
                let r = info.rcWork;
                return (r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1));
            }
        }
    }
    (mx, my, mw, mh)
}

#[cfg(not(target_os = "windows"))]
fn query_work_area(mx: i32, my: i32, mw: i32, mh: i32) -> (i32, i32, i32, i32) {
    (mx, my, mw, mh)
}

#[cfg(target_os = "linux")]
fn x11_window_id(w: &winit::window::Window) -> Option<u64> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let wh = w.window_handle().ok()?;
    match wh.as_raw() {
        RawWindowHandle::Xlib(h) => Some(h.window),
        RawWindowHandle::Xcb(h) => Some(h.window.get() as u64),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn configure_popup_x11(w: &winit::window::Window, is_overlay: bool) {
    use std::ffi::{c_char, c_int, c_ulong, c_void};
    let Some(xid) = x11_window_id(w) else {
        return;
    };
    unsafe {
        let lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY);
        if lib.is_null() {
            return;
        }
        type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
        type XCloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;
        type XInternAtomFn = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_ulong;
        type XChangePropertyFn = unsafe extern "C" fn(
            *mut c_void,
            c_ulong,
            c_ulong,
            c_ulong,
            c_int,
            c_int,
            *const u8,
            c_int,
        ) -> c_int;
        type XFlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;

        let open: XOpenDisplayFn = match libc::dlsym(lib, c"XOpenDisplay".as_ptr()) {
            p if !p.is_null() => std::mem::transmute::<*mut c_void, XOpenDisplayFn>(p),
            _ => return,
        };
        let close: XCloseDisplayFn = match libc::dlsym(lib, c"XCloseDisplay".as_ptr()) {
            p if !p.is_null() => std::mem::transmute::<*mut c_void, XCloseDisplayFn>(p),
            _ => return,
        };
        let intern: XInternAtomFn = match libc::dlsym(lib, c"XInternAtom".as_ptr()) {
            p if !p.is_null() => std::mem::transmute::<*mut c_void, XInternAtomFn>(p),
            _ => return,
        };
        let change: XChangePropertyFn = match libc::dlsym(lib, c"XChangeProperty".as_ptr()) {
            p if !p.is_null() => std::mem::transmute::<*mut c_void, XChangePropertyFn>(p),
            _ => return,
        };
        let flush: XFlushFn = match libc::dlsym(lib, c"XFlush".as_ptr()) {
            p if !p.is_null() => std::mem::transmute::<*mut c_void, XFlushFn>(p),
            _ => return,
        };

        let dpy = open(std::ptr::null());
        if dpy.is_null() {
            return;
        }
        const XA_ATOM: c_ulong = 4;
        const PROP_MODE_REPLACE: c_int = 0;

        let state_atom = intern(dpy, c"_NET_WM_STATE".as_ptr(), 0);
        let above_atom = intern(dpy, c"_NET_WM_STATE_ABOVE".as_ptr(), 0);
        let skip_tb = intern(dpy, c"_NET_WM_STATE_SKIP_TASKBAR".as_ptr(), 0);
        let skip_pg = intern(dpy, c"_NET_WM_STATE_SKIP_PAGER".as_ptr(), 0);
        let states = [above_atom, skip_tb, skip_pg];
        change(
            dpy,
            xid as c_ulong,
            state_atom,
            XA_ATOM,
            32,
            PROP_MODE_REPLACE,
            states.as_ptr() as *const u8,
            states.len() as c_int,
        );

        if !is_overlay {
            let wt_atom = intern(dpy, c"_NET_WM_WINDOW_TYPE".as_ptr(), 0);
            let tooltip = intern(dpy, c"_NET_WM_WINDOW_TYPE_TOOLTIP".as_ptr(), 0);
            change(
                dpy,
                xid as c_ulong,
                wt_atom,
                XA_ATOM,
                32,
                PROP_MODE_REPLACE,
                &tooltip as *const c_ulong as *const u8,
                1,
            );
        }

        flush(dpy);
        close(dpy);
    }
}

#[cfg(target_os = "linux")]
fn force_activate_x11(w: &winit::window::Window) {
    use std::ffi::{c_char, c_int, c_long, c_ulong, c_void};
    let Some(xid) = x11_window_id(w) else {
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
        let lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY);
        if lib.is_null() {
            return;
        }
        type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
        type XCloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;
        type XDefaultRootFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;
        type XInternAtomFn = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_ulong;
        type XSendEventFn =
            unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_long, *mut c_void) -> c_int;
        type XSetInputFocusFn = unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_ulong) -> c_int;
        type XFlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;

        let sym = |name: &std::ffi::CStr| -> Option<*mut c_void> {
            let p = libc::dlsym(lib, name.as_ptr());
            (!p.is_null()).then_some(p)
        };
        let (Some(p_open), Some(p_close), Some(p_root), Some(p_intern), Some(p_send), Some(p_focus), Some(p_flush)) = (
            sym(c"XOpenDisplay"),
            sym(c"XCloseDisplay"),
            sym(c"XDefaultRootWindow"),
            sym(c"XInternAtom"),
            sym(c"XSendEvent"),
            sym(c"XSetInputFocus"),
            sym(c"XFlush"),
        ) else {
            return;
        };
        let open = std::mem::transmute::<*mut c_void, XOpenDisplayFn>(p_open);
        let close = std::mem::transmute::<*mut c_void, XCloseDisplayFn>(p_close);
        let def_root = std::mem::transmute::<*mut c_void, XDefaultRootFn>(p_root);
        let intern = std::mem::transmute::<*mut c_void, XInternAtomFn>(p_intern);
        let send = std::mem::transmute::<*mut c_void, XSendEventFn>(p_send);
        let set_focus = std::mem::transmute::<*mut c_void, XSetInputFocusFn>(p_focus);
        let flush = std::mem::transmute::<*mut c_void, XFlushFn>(p_flush);

        let dpy = open(std::ptr::null());
        if dpy.is_null() {
            return;
        }
        let root = def_root(dpy);
        let active_atom = intern(dpy, c"_NET_ACTIVE_WINDOW".as_ptr(), 0);
        let mut ev = XClientMessageEvent {
            ev_type: 33,
            serial: 0,
            send_event: 1,
            display: dpy,
            window: xid as c_ulong,
            message_type: active_atom,
            format: 32,
            data: [2, 0, 0, 0, 0],
        };
        const MASK: c_long = (1 << 19) | (1 << 20);
        send(
            dpy,
            root,
            0,
            MASK,
            &mut ev as *mut XClientMessageEvent as *mut c_void,
        );
        set_focus(dpy, xid as c_ulong, 2, 0);
        flush(dpy);
        close(dpy);
    }
}
