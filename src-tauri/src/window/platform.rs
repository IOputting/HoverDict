#[cfg(target_os = "linux")]
use gtk::prelude::{GtkWindowExt, WidgetExt};

pub fn configure_popup_window(win: &tauri::WebviewWindow) {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let is_overlay = win.label() == "overlay";
    #[cfg(target_os = "linux")]
    if let Ok(gtk_win) = win.gtk_window() {
        gtk_win.set_decorated(false);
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
            // SAFETY: `hwnd` is a valid live Win32 window handle owned by Tauri on the UI thread;
            // the DWM attribute pointers reference stack `u32` values matching `cb_attribute`.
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
            // SAFETY: `hwnd` is a valid Win32 HWND; `LoadImageW` with `LR_SHARED` returns a
            // shared icon handle owned by the OS that does not require `DestroyIcon`.
            unsafe {
                let hinst = GetModuleHandleW(std::ptr::null());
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

#[cfg(target_os = "linux")]
pub(super) fn force_activate_overlay_linux(gtk_win: &gtk::ApplicationWindow) {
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
    // SAFETY: Function pointers loaded from process-wide shared libraries are immutable and thread-safe.
    unsafe impl Send for X11ActivateApi {}
    unsafe impl Sync for X11ActivateApi {}

    static API: OnceLock<Option<X11ActivateApi>> = OnceLock::new();
    let Some(api) = API
        .get_or_init(|| {
            // SAFETY: Dynamically resolves standard GDK3/X11 symbols once per process and validates non-null.
            unsafe {
                let gdk_lib =
                    libc::dlopen(c"libgdk-3.so.0".as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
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
            }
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

    // SAFETY: `gdk_win` is a live GDK window on the GTK main thread; X11 display is opened and closed locally.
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
        (api.set_focus)(dpy, xid, 2, 0);
        (api.flush)(dpy);
        (api.close_dpy)(dpy);
    }
}

#[cfg(target_os = "windows")]
pub(super) fn force_activate_overlay_windows(win: &tauri::WebviewWindow) {
    if let Ok(hwnd) = win.hwnd() {
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
        };
        // SAFETY: `hwnd` is a live Win32 HWND on the UI thread; thread input attachment is always paired with detach.
        unsafe {
            let raw = hwnd.0 as windows_sys::Win32::Foundation::HWND;
            let fg = GetForegroundWindow();
            let fg_tid = if fg.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, std::ptr::null_mut())
            };
            let cur_tid = GetCurrentThreadId();
            let attached =
                fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(fg_tid, cur_tid, 1) != 0;
            let _ = BringWindowToTop(raw);
            let _ = SetForegroundWindow(raw);
            let _ = SetFocus(raw);
            if attached {
                let _ = AttachThreadInput(fg_tid, cur_tid, 0);
            }
        }
    }
}
