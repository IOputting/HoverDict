//! Cross-platform native window hooks via Slint's `WinitWindowAccessor` + `raw-window-handle`.
//! Designed for `renderer-software` (lowest RAM & binary size) while preserving pixel-perfect
//! rounded corners (`SetWindowRgn`), true transparent/peekable OCR overlays (`CombineRgn` +
//! `SetWindowRgn`), direct Win32 multi-monitor enumeration, and X11/macOS support.

use hoverdict_core::geometry::MonitorRect;
use slint::winit_030::{winit, WinitWindowAccessor};

use crate::icons::app_icon_rgba;

pub fn apply_native_win_icon(win: &slint::Window) {
    let _ = win.with_winit_window(|w| {
        #[cfg(target_os = "windows")]
        {
            if let Some(raw) = win32_hwnd(w) {
                use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetSystemMetrics, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON,
                    LR_SHARED, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
                };
                unsafe {
                    let hinst = GetModuleHandleW(std::ptr::null());
                    let sm_w = GetSystemMetrics(SM_CXSMICON).max(16);
                    let sm_h = GetSystemMetrics(SM_CYSMICON).max(16);
                    let bg_w = GetSystemMetrics(SM_CXICON).max(32);
                    let bg_h = GetSystemMetrics(SM_CYICON).max(32);
                    // `winres` embeds the default app icon at resource ID 1 (Tauri used 32512).
                    let mut h_small: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();
                    let mut h_big: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();
                    for id in [1usize, 32512usize] {
                        let res_id = id as *const u16;
                        if h_small.is_null() {
                            h_small = LoadImageW(hinst, res_id, IMAGE_ICON, sm_w, sm_h, LR_SHARED);
                        }
                        if h_big.is_null() {
                            h_big = LoadImageW(hinst, res_id, IMAGE_ICON, bg_w, bg_h, LR_SHARED);
                        }
                        if !h_small.is_null() && !h_big.is_null() {
                            break;
                        }
                    }
                    if !h_small.is_null() {
                        SendMessageW(raw, WM_SETICON, ICON_SMALL as usize, h_small as isize);
                    }
                    if !h_big.is_null() {
                        SendMessageW(raw, WM_SETICON, ICON_BIG as usize, h_big as isize);
                    }
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                        SWP_NOZORDER,
                    };
                    let _ = SetWindowPos(
                        raw,
                        std::ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                    // Only fall back to PNG icon if the crisp multi-res .ico failed to load.
                    if !h_small.is_null() && !h_big.is_null() {
                        return;
                    }
                }
            }
        }
        if let Some((rgba, iw, ih)) = app_icon_rgba() {
            if let Ok(icon) = winit::window::Icon::from_rgba(rgba, iw, ih) {
                #[cfg(target_os = "windows")]
                {
                    use winit::platform::windows::WindowExtWindows;
                    w.set_taskbar_icon(Some(icon.clone()));
                }
                w.set_window_icon(Some(icon));
            }
        }
    });
}

/// Match the native Windows 11 titlebar caption & text color to HoverDict's warm Ghost dark/light
/// theme (`Theme.bg` / `Theme.text`) so the titlebar and client area look seamlessly unified.
pub fn apply_window_titlebar_theme(win: &slint::Window, dark: bool) {
    #[cfg(target_os = "windows")]
    {
        let _ = win.with_winit_window(|w| {
            if let Some(raw) = win32_hwnd(w) {
                #[link(name = "dwmapi")]
                extern "system" {
                    fn DwmSetWindowAttribute(
                        hwnd: windows_sys::Win32::Foundation::HWND,
                        dw_attribute: u32,
                        pv_attribute: *const std::ffi::c_void,
                        cb_attribute: u32,
                    ) -> i32;
                }
                const DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1: u32 = 19;
                const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
                const DWMWA_CAPTION_COLOR: u32 = 35;
                const DWMWA_TEXT_COLOR: u32 = 36;
                // COLORREF is 0x00BBGGRR:
                // Dark:  bg=#1c1c1e -> 0x001e1c1c, text=#faf6ee -> 0x00eef6fa
                // Light: bg=#f7f6f4 -> 0x00f4f6f7, text=#211f1c -> 0x001c1f21
                let use_dark: u32 = if dark { 1 } else { 0 };
                let caption_color: u32 = if dark { 0x001e_1c1c } else { 0x00f4_f6f7 };
                let text_color: u32 = if dark { 0x00ee_f6fa } else { 0x001c_1f21 };
                unsafe {
                    if DwmSetWindowAttribute(
                        raw,
                        DWMWA_USE_IMMERSIVE_DARK_MODE,
                        &use_dark as *const u32 as *const _,
                        std::mem::size_of::<u32>() as u32,
                    ) != 0
                    {
                        let _ = DwmSetWindowAttribute(
                            raw,
                            DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1,
                            &use_dark as *const u32 as *const _,
                            std::mem::size_of::<u32>() as u32,
                        );
                    }
                    let _ = DwmSetWindowAttribute(
                        raw,
                        DWMWA_CAPTION_COLOR,
                        &caption_color as *const u32 as *const _,
                        std::mem::size_of::<u32>() as u32,
                    );
                    let _ = DwmSetWindowAttribute(
                        raw,
                        DWMWA_TEXT_COLOR,
                        &text_color as *const u32 as *const _,
                        std::mem::size_of::<u32>() as u32,
                    );
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                        SWP_NOZORDER,
                    };
                    let _ = SetWindowPos(
                        raw,
                        std::ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }
            }
        });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (win, dark);
}

#[cfg(target_os = "windows")]
fn win32_hwnd(w: &winit::window::Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let wh = w.window_handle().ok()?;
    match wh.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as windows_sys::Win32::Foundation::HWND),
        _ => None,
    }
}

pub fn configure_popup_window(win: &slint::Window, is_overlay: bool) {
    let _ = win.with_winit_window(|w| {
        w.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
        w.set_decorations(false);

        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::WindowExtWindows;
            w.set_skip_taskbar(true);
            if let Some(raw) = win32_hwnd(w) {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, GWL_STYLE,
                    HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                    WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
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
                    let strip = (WS_BORDER
                        | WS_THICKFRAME
                        | WS_DLGFRAME
                        | WS_CAPTION
                        | WS_SYSMENU
                        | WS_MINIMIZEBOX
                        | WS_MAXIMIZEBOX) as isize;
                    SetWindowLongPtrW(raw, GWL_STYLE, (style & !strip) | (WS_POPUP as isize));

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

                    let _ = SetWindowPos(
                        raw,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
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

/// Hint Windows to release freed heap / softbuffer / GDI pages from the process working set
/// when heavy windows are hidden or destroyed. Zero impact on active rendering performance.
pub fn trim_process_working_set() {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn SetProcessWorkingSetSize(h_process: isize, min_size: usize, max_size: usize) -> i32;
        }
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }
}

/// Apply a rounded-rectangle clip region on Windows using explicit physical dimensions `(pw, ph)`
/// so `SetWindowRgn` never reads a stale/0x0 `outer_size()` while `WM_SIZE` is coalescing.
pub fn apply_rounded_region_phys(
    win: &slint::Window,
    pw: i32,
    ph: i32,
    radius_logical: f64,
    inset_logical: f64,
) {
    #[cfg(target_os = "windows")]
    {
        if pw <= 4 || ph <= 4 {
            return;
        }
        let _ = win.with_winit_window(|w| {
            if let Some(raw) = win32_hwnd(w) {
                use windows_sys::Win32::Graphics::Gdi::{
                    CreateRoundRectRgn, DeleteObject, SetWindowRgn,
                };
                let sf = w.scale_factor().max(0.5);
                let inset = (inset_logical * sf).round() as i32;
                let diam = (radius_logical * 2.0 * sf).round() as i32;
                let right = (pw - inset).max(inset + 4);
                let bottom = (ph - inset).max(inset + 4);
                unsafe {
                    let rgn = CreateRoundRectRgn(inset, inset, right + 1, bottom + 1, diam, diam);
                    if !rgn.is_null() {
                        // Ownership of `rgn` transfers to OS only when SetWindowRgn succeeds (non-zero).
                        if SetWindowRgn(raw, rgn, 1) == 0 {
                            let _ = DeleteObject(rgn);
                        }
                    }
                }
            }
        });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (win, pw, ph, radius_logical, inset_logical);
}

/// Apply a rounded-rectangle clip region on Windows using current outer window size.
pub fn apply_rounded_region(win: &slint::Window, radius_logical: f64, inset_logical: f64) {
    #[cfg(target_os = "windows")]
    {
        let mut sz_pair = None;
        let _ = win.with_winit_window(|w| {
            let sz = w.outer_size();
            sz_pair = Some((sz.width as i32, sz.height as i32));
        });
        if let Some((pw, ph)) = sz_pair {
            apply_rounded_region_phys(win, pw, ph, radius_logical, inset_logical);
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (win, radius_logical, inset_logical);
}

/// Apply a multi-rectangle rounded clip region on Windows `OverlayWindow` via `CombineRgn(RGN_OR)`.
/// Only the actual translated block rects and floating toolbar pill are painted/opaque;
/// every pixel outside those rects is 100% native OS transparent with zero black borders and zero GPU RAM.
/// Passing an empty slice hides the entire overlay visually (e.g. during `Space` peek) while keeping focus.
pub fn apply_overlay_region(win: &slint::Window, rects_logical: &[(f64, f64, f64, f64, f64)]) {
    #[cfg(target_os = "windows")]
    {
        let _ = win.with_winit_window(|w| {
            if let Some(raw) = win32_hwnd(w) {
                use windows_sys::Win32::Graphics::Gdi::{
                    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, InvalidateRect,
                    SetWindowRgn, RGN_OR,
                };
                let sf = w.scale_factor().max(0.5);
                unsafe {
                    let acc = CreateRectRgn(0, 0, 0, 0);
                    if acc.is_null() {
                        return;
                    }
                    for &(lx, ly, lw, lh, lr) in rects_logical {
                        if lw <= 0.5 || lh <= 0.5 {
                            continue;
                        }
                        let x0 = (lx * sf).floor() as i32;
                        let y0 = (ly * sf).floor() as i32;
                        let x1 = ((lx + lw) * sf).ceil() as i32;
                        let y1 = ((ly + lh) * sf).ceil() as i32;
                        let diam = (lr * 2.0 * sf).round().max(0.0) as i32;
                        let part = if diam > 0 {
                            CreateRoundRectRgn(x0, y0, x1 + 1, y1 + 1, diam, diam)
                        } else {
                            CreateRectRgn(x0, y0, x1, y1)
                        };
                        if !part.is_null() {
                            let _ = CombineRgn(acc, acc, part, RGN_OR);
                            let _ = DeleteObject(part);
                        }
                    }
                    // Ownership of `acc` transfers to the OS on success.
                    if SetWindowRgn(raw, acc, 1) == 0 {
                        let _ = DeleteObject(acc);
                    }
                    let _ = InvalidateRect(raw, std::ptr::null(), 0);
                }
            }
        });
        win.request_redraw();
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (win, rects_logical);
}

/// Atomically position & resize a frameless topmost popup/overlay in platform coordinates
/// (physical pixels on Windows/Linux, logical points on macOS).
/// On Windows mixed-DPI multi-monitor setups, moving a window across monitors synchronously
/// triggers `WM_DPICHANGED` (where winit applies Windows's `suggested_rect`). A second
/// `SetWindowPos` immediately after guarantees the exact target rect on the destination monitor.
pub fn position_popup_window(
    win: &slint::Window,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    activate: bool,
    show: bool,
) {
    let tw = w.max(16);
    let th = h.max(16);
    let _ = win.with_winit_window(|ww| {
        #[cfg(target_os = "windows")]
        {
            if let Some(raw) = win32_hwnd(ww) {
                use windows_sys::Win32::Foundation::RECT;
                use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetWindowRect, SetWindowPos, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
                    SWP_SHOWWINDOW,
                };
                let mut flags = SWP_FRAMECHANGED;
                if show {
                    flags |= SWP_SHOWWINDOW;
                }
                if !activate {
                    flags |= SWP_NOACTIVATE;
                }
                unsafe {
                    let _ = SetWindowPos(raw, HWND_TOPMOST, x, y, tw, th, flags);
                    // Only run a second pass if WM_DPICHANGED actually overrode the target rect.
                    let mut rc: RECT = std::mem::zeroed();
                    if GetWindowRect(raw, &mut rc) != 0 {
                        let cur_w = rc.right - rc.left;
                        let cur_h = rc.bottom - rc.top;
                        if (rc.left - x).abs() > 1
                            || (rc.top - y).abs() > 1
                            || (cur_w - tw).abs() > 1
                            || (cur_h - th).abs() > 1
                        {
                            let _ = SetWindowPos(raw, HWND_TOPMOST, x, y, tw, th, flags);
                        }
                    }
                    let _ = InvalidateRect(raw, std::ptr::null(), 0);
                }
            }
            win.set_size(slint::PhysicalSize::new(tw as u32, th as u32));
            win.request_redraw();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = (activate, show);
            ww.set_outer_position(winit::dpi::LogicalPosition::new(x as f64, y as f64));
            let _ = ww.request_inner_size(winit::dpi::LogicalSize::new(tw as f64, th as f64));
            win.set_size(slint::LogicalSize::new(tw as f32, th as f32));
            win.request_redraw();
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let _ = (activate, show);
            ww.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
            let _ = ww.request_inner_size(winit::dpi::PhysicalSize::new(tw as u32, th as u32));
            win.set_size(slint::PhysicalSize::new(tw as u32, th as u32));
            win.request_redraw();
        }
    });
}

pub fn force_activate_overlay(win: &slint::Window) {
    let _ = win.with_winit_window(|w| {
        #[cfg(target_os = "windows")]
        {
            if let Some(raw) = win32_hwnd(w) {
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
        #[cfg(target_os = "windows")]
        {
            if let Some(raw) = win32_hwnd(ww) {
                use windows_sys::Win32::Foundation::RECT;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetClientRect, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE,
                    SWP_NOZORDER,
                };
                let (sw, sh, flags) = match (w, h) {
                    (Some(cw), Some(ch)) => {
                        // Convert saved inner/client dimensions to outer frame dimensions for SetWindowPos.
                        let (mut frame_w, mut frame_h) = (0i32, 0i32);
                        unsafe {
                            let mut wrc: RECT = std::mem::zeroed();
                            let mut crc: RECT = std::mem::zeroed();
                            if GetWindowRect(raw, &mut wrc) != 0
                                && GetClientRect(raw, &mut crc) != 0
                            {
                                frame_w = ((wrc.right - wrc.left) - (crc.right - crc.left)).max(0);
                                frame_h = ((wrc.bottom - wrc.top) - (crc.bottom - crc.top)).max(0);
                            }
                        }
                        (
                            cw.max(16) as i32 + frame_w,
                            ch.max(16) as i32 + frame_h,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    }
                    _ => (0, 0, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE),
                };
                unsafe {
                    let _ = SetWindowPos(raw, std::ptr::null_mut(), x, y, sw, sh, flags);
                    if (flags & SWP_NOSIZE) == 0 {
                        let mut rc: RECT = std::mem::zeroed();
                        if GetWindowRect(raw, &mut rc) != 0 {
                            let cur_w = rc.right - rc.left;
                            let cur_h = rc.bottom - rc.top;
                            if (rc.left - x).abs() > 1
                                || (rc.top - y).abs() > 1
                                || (cur_w - sw).abs() > 1
                                || (cur_h - sh).abs() > 1
                            {
                                let _ = SetWindowPos(raw, std::ptr::null_mut(), x, y, sw, sh, flags);
                            }
                        }
                    }
                }
            } else {
                ww.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
                if let (Some(sw), Some(sh)) = (w, h) {
                    let _ = ww.request_inner_size(winit::dpi::PhysicalSize::new(sw, sh));
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            ww.set_outer_position(winit::dpi::LogicalPosition::new(x as f64, y as f64));
            if let (Some(sw), Some(sh)) = (w, h) {
                let _ = ww.request_inner_size(winit::dpi::LogicalSize::new(sw as f64, sh as f64));
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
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

/// Direct OS monitor enumeration on Windows (works even when no Slint/winit window is visible yet,
/// with full per-monitor DPI, work area, and negative secondary monitor coordinates).
#[cfg(target_os = "windows")]
pub fn enumerate_monitors_os() -> Vec<MonitorRect> {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{BOOL, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

    type GetDpiForMonitorFn =
        unsafe extern "system" fn(HMONITOR, i32, *mut u32, *mut u32) -> i32;

    static GET_DPI_FN: OnceLock<Option<GetDpiForMonitorFn>> = OnceLock::new();
    let get_dpi = *GET_DPI_FN.get_or_init(|| unsafe {
        let lib = LoadLibraryA(c"shcore.dll".as_ptr() as *const u8);
        if lib.is_null() {
            return None;
        }
        let proc = GetProcAddress(lib, c"GetDpiForMonitor".as_ptr() as *const u8)?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            GetDpiForMonitorFn,
        >(proc))
    });

    struct EnumCtx {
        list: Vec<MonitorRect>,
        get_dpi: Option<GetDpiForMonitorFn>,
    }

    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let ctx = &mut *(data as *mut EnumCtx);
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
            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            if let Some(f) = ctx.get_dpi {
                let _ = f(hmon, 0 /* MDT_EFFECTIVE_DPI */, &mut dpi_x, &mut dpi_y);
            }
            let scale = (dpi_x.max(48) as f64 / 96.0).max(0.5);
            let rm = info.rcMonitor;
            let rw = info.rcWork;
            ctx.list.push(MonitorRect {
                x: rm.left,
                y: rm.top,
                w: (rm.right - rm.left).max(1),
                h: (rm.bottom - rm.top).max(1),
                work_x: rw.left,
                work_y: rw.top,
                work_w: (rw.right - rw.left).max(1),
                work_h: (rw.bottom - rw.top).max(1),
                scale,
                is_primary: (info.dwFlags & 1 /* MONITORINFOF_PRIMARY */) != 0,
            });
        }
        1
    }

    let mut ctx = EnumCtx {
        list: Vec::new(),
        get_dpi,
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(callback),
            &mut ctx as *mut EnumCtx as LPARAM,
        );
    }
    ctx.list
}

#[cfg(not(target_os = "windows"))]
pub fn enumerate_monitors_os() -> Vec<MonitorRect> {
    Vec::new()
}

pub fn read_available_monitors(win: &slint::Window) -> Vec<MonitorRect> {
    #[cfg(target_os = "windows")]
    {
        let _ = win;
        let os_mons = enumerate_monitors_os();
        if !os_mons.is_empty() {
            return os_mons;
        }
    }
    let mut result = Vec::new();
    let _ = win.with_winit_window(|ww| {
        let primary_pos = ww.primary_monitor().map(|m| m.position());
        for m in ww.available_monitors() {
            let p = m.position();
            let s = m.size();
            let sf = m.scale_factor().max(0.5);
            let is_primary = primary_pos.map(|pp| pp == p).unwrap_or(false);
            #[cfg(target_os = "macos")]
            {
                result.push(MonitorRect {
                    x: (p.x as f64 / sf).round() as i32,
                    y: (p.y as f64 / sf).round() as i32,
                    w: (s.width as f64 / sf).round() as i32,
                    h: (s.height as f64 / sf).round() as i32,
                    work_x: (p.x as f64 / sf).round() as i32,
                    work_y: (p.y as f64 / sf).round() as i32,
                    work_w: (s.width as f64 / sf).round() as i32,
                    work_h: (s.height as f64 / sf).round() as i32,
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
                    work_x: p.x,
                    work_y: p.y,
                    work_w: s.width as i32,
                    work_h: s.height as i32,
                    scale: sf,
                    is_primary,
                });
            }
        }
    });
    result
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
