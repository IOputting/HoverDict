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

#[cfg(target_os = "windows")]
#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: windows_sys::Win32::Foundation::HWND,
        dw_attribute: u32,
        pv_attribute: *const std::ffi::c_void,
        cb_attribute: u32,
    ) -> i32;
}

/// Match the native Windows 11 titlebar caption & text color to HoverDict's warm Ghost dark/light
/// theme (`Theme.bg` / `Theme.text`) so the titlebar and client area look seamlessly unified.
pub fn apply_window_titlebar_theme(win: &slint::Window, dark: bool) {
    #[cfg(target_os = "windows")]
    {
        let _ = win.with_winit_window(|w| {
            if let Some(raw) = win32_hwnd(w) {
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

#[cfg(target_os = "macos")]
fn appkit_ns_view(w: &winit::window::Window) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let wh = w.window_handle().ok()?;
    match wh.as_raw() {
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr()),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
extern "C" {
    fn hd_macos_configure_popup(ns_view: *mut std::ffi::c_void, is_overlay: bool);
    fn hd_macos_configure_mini(ns_view: *mut std::ffi::c_void);
    fn hd_macos_order_front_regardless(ns_view: *mut std::ffi::c_void);
    fn hd_macos_set_window_alpha(ns_view: *mut std::ffi::c_void, alpha: f64);
    fn hd_macos_hide_window_immediately(ns_view: *mut std::ffi::c_void);
    fn hd_macos_apply_overlay_region(
        ns_view: *mut std::ffi::c_void,
        rects: *const f64,
        count: i32,
    ) -> bool;
}

#[cfg(target_os = "macos")]
pub fn configure_macos_mini_window(win: &slint::Window) {
    let _ = win.with_winit_window(|w| {
        if let Some(view) = appkit_ns_view(w) {
            unsafe {
                hd_macos_configure_mini(view);
            }
        }
    });
}

#[cfg(target_os = "macos")]
pub fn order_front_macos_regardless(win: &slint::Window) {
    let _ = win.with_winit_window(|w| {
        if let Some(view) = appkit_ns_view(w) {
            unsafe {
                hd_macos_order_front_regardless(view);
            }
        }
    });
}

#[cfg(target_os = "macos")]
pub fn set_macos_window_alpha(win: &slint::Window, alpha: f64) {
    let _ = win.with_winit_window(|w| {
        if let Some(view) = appkit_ns_view(w) {
            unsafe {
                hd_macos_set_window_alpha(view, alpha);
            }
        }
    });
}

#[cfg(target_os = "macos")]
pub fn hide_macos_window_immediately(win: &slint::Window) {
    let _ = win.with_winit_window(|w| {
        if let Some(view) = appkit_ns_view(w) {
            unsafe {
                hd_macos_hide_window_immediately(view);
            }
        }
    });
}

#[cfg(target_os = "windows")]
mod popup;

pub fn configure_popup_window(win: &slint::Window, is_overlay: bool) {
    let _ = win.with_winit_window(|w| {
        #[cfg(not(target_os = "windows"))]
        {
            w.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
            w.set_decorations(false);
        }

        #[cfg(target_os = "windows")]
        if let Some(raw) = win32_hwnd(w) {
            popup::configure(raw, is_overlay);
        }

        #[cfg(target_os = "linux")]
        {
            configure_popup_x11(w, is_overlay);
        }

        #[cfg(target_os = "macos")]
        if let Some(view) = appkit_ns_view(w) {
            unsafe {
                hd_macos_configure_popup(view, is_overlay);
            }
        }
    });
}

pub fn configure_toast_window(win: &slint::Window) {
    let _ = win.with_winit_window(|w| {
        #[cfg(not(target_os = "windows"))]
        {
            w.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
            w.set_decorations(false);
        }

        #[cfg(target_os = "windows")]
        if let Some(raw) = win32_hwnd(w) {
            popup::configure_click_through(raw);
        }

        #[cfg(target_os = "linux")]
        {
            configure_popup_x11(w, false);
            apply_x11_click_through(w);
        }

        #[cfg(target_os = "macos")]
        if let Some(view) = appkit_ns_view(w) {
            unsafe {
                hd_macos_configure_popup(view, false);
            }
        }
    });
}

/// Returns `true` when Slint has already materialized the backing winit window / OS handle.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn has_winit_window(win: &slint::Window) -> bool {
    win.with_winit_window(|_| ()).is_some()
}

/// Hint the OS allocator to release freed heap / softbuffer / GDI pages from the process
/// working set when heavy windows are hidden or destroyed. Zero impact on active rendering.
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
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}

/// Apply a rounded-rectangle clip region using explicit physical dimensions `(pw, ph)`
/// so OS shape APIs never read a stale/0x0 `outer_size()` while resize events are coalescing.
/// - Windows: `CreateRoundRectRgn` + `SetWindowRgn`
/// - Linux X11 / XWayland: `XShapeCombineRectangles` (`ShapeBounding` + `ShapeInput`)
pub fn apply_rounded_region_phys(
    win: &slint::Window,
    pw: i32,
    ph: i32,
    radius_logical: f64,
    inset_logical: f64,
) {
    if pw <= 4 || ph <= 4 {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = win.with_winit_window(|w| {
            if let Some(raw) = win32_hwnd(w) {
                use windows_sys::Win32::Graphics::Gdi::{
                    CreateRoundRectRgn, DeleteObject, InvalidateRect, SetWindowRgn,
                };
                let sf = w.scale_factor().max(0.5);
                let inset = (inset_logical * sf).round() as i32;
                let diam = (radius_logical * 2.0 * sf).round() as i32;
                let right = (pw - inset).max(inset + 4);
                let bottom = (ph - inset).max(inset + 4);
                unsafe {
                    // CreateRoundRectRgn excludes the right/bottom boundary pixel (right-1, bottom-1),
                    // so pass right + 1, bottom + 1 to preserve symmetrical 4-sided card borders.
                    let rgn = CreateRoundRectRgn(inset, inset, right + 1, bottom + 1, diam, diam);
                    if !rgn.is_null() {
                        // Ownership of `rgn` transfers to OS only when SetWindowRgn succeeds (non-zero).
                        // Pass bRedraw=0 so Win32 doesn't synchronously paint a GDI frame before Slint redraws.
                        if SetWindowRgn(raw, rgn, 0) == 0 {
                            let _ = DeleteObject(rgn);
                        }
                    }
                    let _ = InvalidateRect(raw, std::ptr::null(), 0);
                }
            }
        });
        win.request_redraw();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = win.with_winit_window(|w| {
            let sf = w.scale_factor().max(0.5);
            let inset = (inset_logical * sf).round() as i32;
            let rad = (radius_logical * sf).round() as i32;
            let right = (pw - inset).max(inset + 4);
            let bottom = (ph - inset).max(inset + 4);
            let rects = rounded_rect_scanlines(inset, inset, right, bottom, rad);
            apply_x11_shape_rects(w, &rects);
        });
    }
    #[cfg(target_os = "macos")]
    {
        let _ = win.with_winit_window(|w| {
            if let Some(view) = appkit_ns_view(w) {
                // On macOS, callers pass logical point dimensions `(pw, ph)`.
                let lw = (pw as f64).max(4.0);
                let lh = (ph as f64).max(4.0);
                let rw = (lw - inset_logical * 2.0).max(2.0);
                let rh = (lh - inset_logical * 2.0).max(2.0);
                let rect = [inset_logical, inset_logical, rw, rh, radius_logical];
                unsafe {
                    let _ = hd_macos_apply_overlay_region(view, rect.as_ptr(), 1);
                }
            }
        });
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    let _ = (win, pw, ph, radius_logical, inset_logical);
}

/// Apply a rounded-rectangle clip region using current outer window size.
pub fn apply_rounded_region(win: &slint::Window, radius_logical: f64, inset_logical: f64) {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    {
        let mut sz_pair = None;
        let _ = win.with_winit_window(|w| {
            let sz = w.outer_size();
            #[cfg(target_os = "macos")]
            {
                let sf = w.scale_factor().max(0.5);
                sz_pair = Some((
                    (sz.width as f64 / sf).round() as i32,
                    (sz.height as f64 / sf).round() as i32,
                ));
            }
            #[cfg(not(target_os = "macos"))]
            {
                sz_pair = Some((sz.width as i32, sz.height as i32));
            }
        });
        if let Some((pw, ph)) = sz_pair {
            apply_rounded_region_phys(win, pw, ph, radius_logical, inset_logical);
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    let _ = (win, radius_logical, inset_logical);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(dead_code)] // Variants depend on the native backend.
pub enum RegionResult {
    Submitted,
    Matched,
    Retry,
    Unsupported,
}

/// Apply a multi-rectangle rounded clip region on `OverlayWindow`.
/// - Windows: `CombineRgn(RGN_OR)` + `SetWindowRgn`
/// - Linux X11 / XWayland: `XShapeCombineRectangles` (`ShapeBounding` + `ShapeInput`)
///
/// Only the actual translated block rects and floating toolbar pill are painted/opaque;
/// every pixel outside those rects is 100% native OS transparent & click-through.
/// Passing an empty slice hides the entire overlay visually (e.g. during `Space` peek) while keeping focus.
pub fn apply_overlay_region(win: &slint::Window, rects_logical: &[(f64, f64, f64, f64, f64)]) -> RegionResult {
    #[cfg(target_os = "windows")]
    {
        let mut applied = false;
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
                    let mut ok = true;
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
                        if part.is_null() {
                            ok = false;
                            break;
                        }
                        let comb = CombineRgn(acc, acc, part, RGN_OR);
                        let _ = DeleteObject(part);
                        if comb == 0 {
                            ok = false;
                            break;
                        }
                    }
                    if ok && SetWindowRgn(raw, acc, 0) != 0 {
                        // Ownership of `acc` transfers to the OS on success.
                        applied = true;
                        let _ = InvalidateRect(raw, std::ptr::null(), 0);
                    } else {
                        let _ = DeleteObject(acc);
                    }
                }
            }
        });
        if applied {
            win.request_redraw();
        }
        if applied { RegionResult::Submitted } else { RegionResult::Retry }
    }
    #[cfg(target_os = "linux")]
    {
        let mut result = RegionResult::Retry;
        let _ = win.with_winit_window(|w| {
            let sf = w.scale_factor().max(0.5);
            let mut xrects: Vec<XRectangle> = Vec::with_capacity(rects_logical.len() * 8);
            for &(lx, ly, lw, lh, lr) in rects_logical {
                if lw <= 0.5 || lh <= 0.5 {
                    continue;
                }
                let x0 = (lx * sf).floor() as i32;
                let y0 = (ly * sf).floor() as i32;
                let x1 = ((lx + lw) * sf).ceil() as i32;
                let y1 = ((ly + lh) * sf).ceil() as i32;
                let rad = (lr * sf).round().max(0.0) as i32;
                xrects.extend(rounded_rect_scanlines(x0, y0, x1, y1, rad));
            }
            result = apply_x11_shape_rects(w, &xrects);
        });
        if result == RegionResult::Submitted {
            win.request_redraw();
        }
        result
    }
    #[cfg(target_os = "macos")]
    {
        let mut applied = false;
        let _ = win.with_winit_window(|w| {
            if let Some(view) = appkit_ns_view(w) {
                let mut flat: Vec<f64> = Vec::with_capacity(rects_logical.len() * 5);
                for &(lx, ly, lw, lh, lr) in rects_logical {
                    if lw <= 0.5 || lh <= 0.5 {
                        continue;
                    }
                    flat.extend_from_slice(&[lx, ly, lw, lh, lr]);
                }
                let count = (flat.len() / 5) as i32;
                let ptr = if count > 0 {
                    flat.as_ptr()
                } else {
                    std::ptr::null()
                };
                applied = unsafe { hd_macos_apply_overlay_region(view, ptr, count) };
            }
        });
        if applied {
            win.request_redraw();
            RegionResult::Submitted
        } else {
            RegionResult::Retry
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (win, rects_logical);
        RegionResult::Unsupported
    }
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
                    GetWindowRect, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW,
                };
                let mut flags = 0;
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
            // Do NOT call `win.set_size(...)` here on Windows: `SetWindowPos` synchronously
            // delivers `WM_SIZE` to winit, which updates softbuffer and Slint's SoftwareRenderer
            // atomically. Overriding Slint's size separately can desync framebuffer stride.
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
            // Do NOT call `win.set_size(...)` alongside `ww.request_inner_size(...)`:
            // winit delivers `WindowEvent::Resized` to update softbuffer and Slint's
            // SoftwareRenderer atomically; double-setting size can desync buffer dimensions
            // and cause vertical stretching.
            let _ = ww.request_inner_size(winit::dpi::PhysicalSize::new(tw as u32, th as u32));
            #[cfg(target_os = "linux")]
            x11_move_resize_window(ww, x, y, tw as u32, th as u32);
            win.request_redraw();
        }
    });
}

pub fn is_window_iconic(win: &slint::Window) -> bool {
    #[cfg(target_os = "windows")]
    {
        if win.is_minimized() {
            return true;
        }
        let mut iconic = false;
        let _ = win.with_winit_window(|w| {
            if let Some(raw) = win32_hwnd(w) {
                use windows_sys::Win32::UI::WindowsAndMessaging::IsIconic;
                iconic = unsafe { IsIconic(raw) != 0 };
            }
        });
        iconic
    }
    #[cfg(not(target_os = "windows"))]
    {
        win.is_minimized()
    }
}

pub fn force_activate_overlay(win: &slint::Window) {
    let _ = win.with_winit_window(|w| {
        #[cfg(target_os = "windows")]
        {
            if let Some(raw) = win32_hwnd(w) {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    BringWindowToTop, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
                };
                // Avoid `AttachThreadInput`: attaching to an elevated, UWP, or busy foreground
                // thread can deadlock our UI thread or wedge Windows paint/focus delivery.
                unsafe {
                    if IsIconic(raw) != 0 {
                        let _ = ShowWindow(raw, SW_RESTORE);
                    }
                    let _ = BringWindowToTop(raw);
                    let _ = SetForegroundWindow(raw);
                }
            }
            w.focus_window();
        }
        #[cfg(target_os = "linux")]
        {
            if x11_window_id(w).is_some() {
                force_activate_x11(w);
            } else {
                w.focus_window();
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            w.focus_window();
        }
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
                use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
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
                    let _ = InvalidateRect(raw, std::ptr::null(), 0);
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

#[cfg(any(target_os = "macos", test))]
fn geometry_in_points(physical: [i32; 4], scale: f64) -> [i32; 4] {
    physical.map(|v| (v as f64 / scale.max(0.5)).round() as i32)
}

#[test]
fn retina_save_restore_is_stable_on_negative_origin_screens() {
    let original = [-1210, -53, 361, 231];
    let mut saved = original;
    for scale in [2, 2, 1, 2].into_iter().cycle().take(20) {
        saved = geometry_in_points(saved.map(|v| v * scale), scale as f64);
        assert_eq!(saved, original);
    }
}

pub fn read_window_inner_geom(win: &slint::Window) -> Option<[i32; 4]> {
    let mut out = None;
    let _ = win.with_winit_window(|ww| {
        if let Ok(pos) = ww.outer_position() {
            let sz = ww.inner_size();
            let geometry = [pos.x, pos.y, sz.width as i32, sz.height as i32];
            #[cfg(target_os = "macos")]
            let geometry = geometry_in_points(geometry, ww.scale_factor());
            out = Some(geometry);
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

#[cfg(target_os = "linux")]
mod linux_x11 {
    use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CStr};
    use std::sync::OnceLock;

    #[allow(dead_code)]
    #[repr(C)]
    pub(super) struct XRRMonitorInfo {
        pub name: c_ulong,
        pub primary: c_int,
        pub automatic: c_int,
        pub noutput: c_int,
        pub x: c_int,
        pub y: c_int,
        pub width: c_int,
        pub height: c_int,
        pub mwidth: c_int,
        pub mheight: c_int,
        pub outputs: *mut c_ulong,
    }

    #[allow(dead_code)]
    #[repr(C)]
    pub(super) struct XWindowAttributes {
        pub x: c_int,
        pub y: c_int,
        pub width: c_int,
        pub height: c_int,
        pub border_width: c_int,
        pub depth: c_int,
        pub visual: *mut c_void,
        pub root: c_ulong,
        pub class: c_int,
        pub bit_gravity: c_int,
        pub win_gravity: c_int,
        pub backing_store: c_int,
        pub backing_planes: c_ulong,
        pub backing_pixel: c_ulong,
        pub save_under: c_int,
        pub colormap: c_ulong,
        pub map_installed: c_int,
        pub map_state: c_int,
        pub all_event_masks: c_long,
        pub your_event_mask: c_long,
        pub do_not_propagate_mask: c_long,
        pub override_redirect: c_int,
        pub screen: *mut c_void,
    }

    #[allow(dead_code)]
    #[repr(C)]
    pub(super) struct XSizeHints {
        pub flags: c_long,
        pub x: c_int,
        pub y: c_int,
        pub width: c_int,
        pub height: c_int,
        pub min_width: c_int,
        pub min_height: c_int,
        pub max_width: c_int,
        pub max_height: c_int,
        pub width_inc: c_int,
        pub height_inc: c_int,
        pub min_aspect_x: c_int,
        pub min_aspect_y: c_int,
        pub max_aspect_x: c_int,
        pub max_aspect_y: c_int,
        pub base_width: c_int,
        pub base_height: c_int,
        pub win_gravity: c_int,
    }

    pub(super) struct X11Fns {
        pub open_display: unsafe extern "C" fn(*const c_char) -> *mut c_void,
        pub close_display: unsafe extern "C" fn(*mut c_void) -> c_int,
        pub default_screen: unsafe extern "C" fn(*mut c_void) -> c_int,
        pub default_root: unsafe extern "C" fn(*mut c_void) -> c_ulong,
        pub display_width: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        pub display_height: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        pub intern_atom: unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_ulong,
        pub change_property: unsafe extern "C" fn(
            *mut c_void,
            c_ulong,
            c_ulong,
            c_ulong,
            c_int,
            c_int,
            *const u8,
            c_int,
        ) -> c_int,
        pub send_event:
            unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_long, *mut c_void) -> c_int,
        pub set_input_focus: unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_ulong) -> c_int,
        pub get_window_attributes:
            Option<unsafe extern "C" fn(*mut c_void, c_ulong, *mut XWindowAttributes) -> c_int>,
        pub move_resize_window:
            unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int, c_uint, c_uint) -> c_int,
        pub set_wm_normal_hints: Option<unsafe extern "C" fn(*mut c_void, c_ulong, *mut XSizeHints)>,
        pub flush: unsafe extern "C" fn(*mut c_void) -> c_int,
        pub xrr_get_monitors: Option<
            unsafe extern "C" fn(*mut c_void, c_ulong, c_int, *mut c_int) -> *mut XRRMonitorInfo,
        >,
        pub xrr_free_monitors: Option<unsafe extern "C" fn(*mut XRRMonitorInfo)>,
        pub xshape_combine_rectangles: Option<
            unsafe extern "C" fn(
                *mut c_void,
                c_ulong,
                c_int,
                c_int,
                c_int,
                *const super::XRectangle,
                c_int,
                c_int,
                c_int,
            ),
        >,
    }

    unsafe impl Send for X11Fns {}
    unsafe impl Sync for X11Fns {}

    unsafe fn sym<T>(lib: *mut c_void, name: &CStr) -> Option<T> {
        let p = libc::dlsym(lib, name.as_ptr());
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&p))
        }
    }

    pub(super) fn load() -> Option<&'static X11Fns> {
        static FNS: OnceLock<Option<X11Fns>> = OnceLock::new();
        FNS.get_or_init(|| unsafe {
            let x11 = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY);
            if x11.is_null() {
                return None;
            }
            let xrr = libc::dlopen(c"libXrandr.so.2".as_ptr(), libc::RTLD_LAZY);
            let (xrr_get_monitors, xrr_free_monitors) = if !xrr.is_null() {
                (sym(xrr, c"XRRGetMonitors"), sym(xrr, c"XRRFreeMonitors"))
            } else {
                (None, None)
            };
            let xext = libc::dlopen(c"libXext.so.6".as_ptr(), libc::RTLD_LAZY);
            let xshape_combine_rectangles = if !xext.is_null() {
                sym(xext, c"XShapeCombineRectangles")
            } else {
                None
            };
            Some(X11Fns {
                open_display: sym(x11, c"XOpenDisplay")?,
                close_display: sym(x11, c"XCloseDisplay")?,
                default_screen: sym(x11, c"XDefaultScreen")?,
                default_root: sym(x11, c"XDefaultRootWindow")?,
                display_width: sym(x11, c"XDisplayWidth")?,
                display_height: sym(x11, c"XDisplayHeight")?,
                intern_atom: sym(x11, c"XInternAtom")?,
                change_property: sym(x11, c"XChangeProperty")?,
                send_event: sym(x11, c"XSendEvent")?,
                set_input_focus: sym(x11, c"XSetInputFocus")?,
                get_window_attributes: sym(x11, c"XGetWindowAttributes"),
                move_resize_window: sym(x11, c"XMoveResizeWindow")?,
                set_wm_normal_hints: sym(x11, c"XSetWMNormalHints"),
                flush: sym(x11, c"XFlush")?,
                xrr_get_monitors,
                xrr_free_monitors,
                xshape_combine_rectangles,
            })
        })
        .as_ref()
    }
}

#[cfg(target_os = "linux")]
fn linux_fallback_scale() -> f64 {
    for key in ["GDK_SCALE", "QT_SCALE_FACTOR"] {
        if let Ok(val) = std::env::var(key) {
            if let Ok(f) = val.trim().parse::<f64>() {
                if (0.5..=4.0).contains(&f) {
                    return f;
                }
            }
        }
    }
    if let Ok(out) = std::process::Command::new("xrdb").arg("-query").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            for line in s.lines() {
                if let Some(rest) = line.strip_prefix("Xft.dpi:") {
                    if let Ok(dpi) = rest.trim().parse::<f64>() {
                        if (48.0..=384.0).contains(&dpi) {
                            return (dpi / 96.0).max(0.5);
                        }
                    }
                }
            }
        }
    }
    1.0
}

#[cfg(target_os = "linux")]
pub fn enumerate_monitors_os() -> Vec<MonitorRect> {
    use std::ffi::c_int;
    let Some(fns) = linux_x11::load() else {
        return Vec::new();
    };
    let scale = linux_fallback_scale();
    unsafe {
        let dpy = (fns.open_display)(std::ptr::null());
        if dpy.is_null() {
            return Vec::new();
        }
        let scr = (fns.default_screen)(dpy);
        let root = (fns.default_root)(dpy);

        let mut out = Vec::new();
        if let (Some(get_mons), Some(free_mons)) = (fns.xrr_get_monitors, fns.xrr_free_monitors) {
            let mut count: c_int = 0;
            let ptr = get_mons(dpy, root, 1, &mut count);
            if !ptr.is_null() && count > 0 {
                let slice = std::slice::from_raw_parts(ptr, count as usize);
                for m in slice {
                    if m.width > 0 && m.height > 0 {
                        out.push(MonitorRect {
                            x: m.x,
                            y: m.y,
                            w: m.width,
                            h: m.height,
                            work_x: m.x,
                            work_y: m.y,
                            work_w: m.width,
                            work_h: m.height,
                            scale,
                            is_primary: m.primary != 0,
                        });
                    }
                }
                free_mons(ptr);
            }
        }
        if out.is_empty() {
            let sw = (fns.display_width)(dpy, scr);
            let sh = (fns.display_height)(dpy, scr);
            if sw > 0 && sh > 0 {
                out.push(MonitorRect {
                    x: 0,
                    y: 0,
                    w: sw,
                    h: sh,
                    work_x: 0,
                    work_y: 0,
                    work_w: sw,
                    work_h: sh,
                    scale,
                    is_primary: true,
                });
            }
        }
        (fns.close_display)(dpy);
        out
    }
}

// Query the current topology even before the first winit window is mapped.
// CGDisplayBounds uses the same top-left global point space as CGEventGetLocation.
#[cfg(target_os = "macos")]
pub fn enumerate_monitors_os() -> Vec<MonitorRect> {
    use std::ffi::c_void;

    #[repr(C)]
    struct Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(id: u32) -> Rect;
        fn CGDisplayCopyDisplayMode(id: u32) -> *const c_void;
        fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
        fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
        fn CGDisplayModeRelease(mode: *const c_void);
    }

    let mut ids = [0u32; 32];
    let mut count = 0;
    let mut monitors = Vec::new();
    // SAFETY: the output buffer holds max IDs. Each non-null copied mode is
    // inspected before release, and no borrowed display data escapes.
    unsafe {
        if CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) != 0 {
            return monitors;
        }
        let primary = CGMainDisplayID();
        for id in ids.into_iter().take(count as usize) {
            let bounds = CGDisplayBounds(id);
            let (x, y) = (bounds.x.round() as i32, bounds.y.round() as i32);
            let (w, h) = (bounds.w.round() as i32, bounds.h.round() as i32);
            if w <= 0 || h <= 0 {
                continue;
            }
            let mode = CGDisplayCopyDisplayMode(id);
            let scale = if mode.is_null() {
                1.0
            } else {
                let width = CGDisplayModeGetWidth(mode).max(1);
                let pixels = CGDisplayModeGetPixelWidth(mode);
                CGDisplayModeRelease(mode);
                (pixels as f64 / width as f64).max(1.0)
            };
            monitors.push(MonitorRect {
                x, y, w, h,
                work_x: x,
                work_y: y,
                work_w: w,
                work_h: h,
                scale,
                is_primary: id == primary,
            });
        }
    }
    monitors
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
pub fn enumerate_monitors_os() -> Vec<MonitorRect> {
    Vec::new()
}

pub fn read_available_monitors(win: &slint::Window) -> Vec<MonitorRect> {
    #[cfg(target_os = "windows")]
    {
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
    use std::ffi::{c_int, c_ulong};
    let Some(xid) = x11_window_id(w) else {
        return;
    };
    let Some(fns) = linux_x11::load() else {
        return;
    };
    unsafe {
        let dpy = (fns.open_display)(std::ptr::null());
        if dpy.is_null() {
            return;
        }
        const XA_ATOM: c_ulong = 4;
        const PROP_MODE_REPLACE: c_int = 0;

        let state_atom = (fns.intern_atom)(dpy, c"_NET_WM_STATE".as_ptr(), 0);
        let above_atom = (fns.intern_atom)(dpy, c"_NET_WM_STATE_ABOVE".as_ptr(), 0);
        let skip_tb = (fns.intern_atom)(dpy, c"_NET_WM_STATE_SKIP_TASKBAR".as_ptr(), 0);
        let skip_pg = (fns.intern_atom)(dpy, c"_NET_WM_STATE_SKIP_PAGER".as_ptr(), 0);
        let states = [above_atom, skip_tb, skip_pg];
        (fns.change_property)(
            dpy,
            xid as c_ulong,
            state_atom,
            XA_ATOM,
            32,
            PROP_MODE_REPLACE,
            states.as_ptr() as *const u8,
            states.len() as c_int,
        );

        let wt_atom = (fns.intern_atom)(dpy, c"_NET_WM_WINDOW_TYPE".as_ptr(), 0);
        let wt_val = if !is_overlay {
            (fns.intern_atom)(dpy, c"_NET_WM_WINDOW_TYPE_TOOLTIP".as_ptr(), 0)
        } else {
            (fns.intern_atom)(dpy, c"_NET_WM_WINDOW_TYPE_NORMAL".as_ptr(), 0)
        };
        (fns.change_property)(
            dpy,
            xid as c_ulong,
            wt_atom,
            XA_ATOM,
            32,
            PROP_MODE_REPLACE,
            &wt_val as *const c_ulong as *const u8,
            1,
        );

        (fns.flush)(dpy);
        (fns.close_display)(dpy);
    }
}

#[cfg(target_os = "linux")]
fn force_activate_x11(w: &winit::window::Window) {
    use std::ffi::{c_int, c_long, c_ulong, c_void};
    let Some(xid) = x11_window_id(w) else {
        return;
    };
    let Some(fns) = linux_x11::load() else {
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
        let dpy = (fns.open_display)(std::ptr::null());
        if dpy.is_null() {
            return;
        }
        let root = (fns.default_root)(dpy);
        let active_atom = (fns.intern_atom)(dpy, c"_NET_ACTIVE_WINDOW".as_ptr(), 0);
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
        (fns.send_event)(
            dpy,
            root,
            0,
            MASK,
            &mut ev as *mut XClientMessageEvent as *mut c_void,
        );
        // Only call XSetInputFocus when the window is already IsViewable (2) so X11 never
        // emits a BadMatch error (opcode 42) while the window is still mapping.
        if let Some(get_attrs_fn) = fns.get_window_attributes {
            let mut attr: linux_x11::XWindowAttributes = std::mem::zeroed();
            if get_attrs_fn(dpy, xid as c_ulong, &mut attr) != 0 && attr.map_state == 2 {
                (fns.set_input_focus)(dpy, xid as c_ulong, 2, 0);
            }
        }
        (fns.flush)(dpy);
        (fns.close_display)(dpy);
    }
}

#[cfg(target_os = "linux")]
fn x11_move_resize_window(w: &winit::window::Window, x: i32, y: i32, width: u32, height: u32) {
    use std::ffi::c_ulong;
    let Some(xid) = x11_window_id(w) else {
        return;
    };
    let Some(fns) = linux_x11::load() else {
        return;
    };
    unsafe {
        let dpy = (fns.open_display)(std::ptr::null());
        if dpy.is_null() {
            return;
        }
        if let Some(set_hints) = fns.set_wm_normal_hints {
            let mut hints: linux_x11::XSizeHints = std::mem::zeroed();
            // USPosition (1<<0) | PPosition (1<<2) tells Mutter to honor exact (x, y).
            hints.flags = (1 << 0) | (1 << 2);
            hints.x = x;
            hints.y = y;
            set_hints(dpy, xid as c_ulong, &mut hints);
        }
        (fns.move_resize_window)(dpy, xid as c_ulong, x, y, width.max(1), height.max(1));
        (fns.flush)(dpy);
        (fns.close_display)(dpy);
    }
}

/// Return a short label for the active raw window handle backend (for diagnostics).
pub fn describe_window_backend(win: &slint::Window) -> &'static str {
    let mut label = "unknown";
    let _ = win.with_winit_window(|w| {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(wh) = w.window_handle() {
            label = match wh.as_raw() {
                RawWindowHandle::Xlib(_) => "xlib",
                RawWindowHandle::Xcb(_) => "xcb",
                RawWindowHandle::Wayland(_) => "wayland",
                RawWindowHandle::Win32(_) => "win32",
                RawWindowHandle::AppKit(_) => "appkit",
                _ => "other",
            };
        }
    });
    label
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct XRectangle {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

#[cfg(target_os = "linux")]
fn rounded_rect_scanlines(x0: i32, y0: i32, x1: i32, y1: i32, radius: i32) -> Vec<XRectangle> {
    let w = x1 - x0;
    let h = y1 - y0;
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let clamp_i16 = |v: i32| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    let clamp_u16 = |v: i32| v.clamp(0, u16::MAX as i32) as u16;
    let r = radius.max(0).min(w / 2).min(h / 2);
    if r <= 1 {
        return vec![XRectangle {
            x: clamp_i16(x0),
            y: clamp_i16(y0),
            width: clamp_u16(w),
            height: clamp_u16(h),
        }];
    }
    let mut out = Vec::with_capacity((r as usize) * 2 + 1);
    let rf = r as f64;
    // Top rounded corner scanlines
    for dy in 0..r {
        let cy = rf - (dy as f64 + 0.5);
        let dx = (rf - (rf * rf - cy * cy).max(0.0).sqrt()).floor() as i32;
        let rw = w - dx * 2;
        if rw > 0 {
            out.push(XRectangle {
                x: clamp_i16(x0 + dx),
                y: clamp_i16(y0 + dy),
                width: clamp_u16(rw),
                height: 1,
            });
        }
    }
    // Middle body
    let mid_h = h - r * 2;
    if mid_h > 0 {
        out.push(XRectangle {
            x: clamp_i16(x0),
            y: clamp_i16(y0 + r),
            width: clamp_u16(w),
            height: clamp_u16(mid_h),
        });
    }
    // Bottom rounded corner scanlines
    for dy in 0..r {
        let cy = rf - (dy as f64 + 0.5);
        let dx = (rf - (rf * rf - cy * cy).max(0.0).sqrt()).floor() as i32;
        let rw = w - dx * 2;
        if rw > 0 {
            out.push(XRectangle {
                x: clamp_i16(x0 + dx),
                y: clamp_i16(y1 - 1 - dy),
                width: clamp_u16(rw),
                height: 1,
            });
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn apply_x11_click_through(w: &winit::window::Window) {
    let Some(xid) = x11_window_id(w) else {
        return;
    };
    let Some(fns) = linux_x11::load() else {
        return;
    };
    let Some(combine_rects) = fns.xshape_combine_rectangles else {
        return;
    };
    const SHAPE_INPUT: std::ffi::c_int = 2;
    const SHAPE_SET: std::ffi::c_int = 0;
    const UNSORTED: std::ffi::c_int = 0;
    unsafe {
        let dpy = (fns.open_display)(std::ptr::null());
        if dpy.is_null() {
            return;
        }
        combine_rects(
            dpy,
            xid as std::ffi::c_ulong,
            SHAPE_INPUT,
            0,
            0,
            std::ptr::null(),
            0,
            SHAPE_SET,
            UNSORTED,
        );
        (fns.flush)(dpy);
        (fns.close_display)(dpy);
    }
}

#[cfg(target_os = "linux")]
fn apply_x11_shape_rects(w: &winit::window::Window, rects: &[XRectangle]) -> RegionResult {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    let Some(xid) = x11_window_id(w) else {
        use raw_window_handle::HasWindowHandle;
        return if w.window_handle().is_err() { RegionResult::Retry } else { RegionResult::Unsupported };
    };
    type LastShapeCache = Mutex<HashMap<u64, Vec<XRectangle>>>;
    static LAST_SHAPE: OnceLock<LastShapeCache> = OnceLock::new();
    let cache = LAST_SHAPE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if g.get(&xid).is_some_and(|prev| prev.as_slice() == rects) {
            return RegionResult::Matched;
        }
    }
    let Some(fns) = linux_x11::load() else {
        return RegionResult::Unsupported;
    };
    let Some(combine_rects) = fns.xshape_combine_rectangles else {
        return RegionResult::Unsupported;
    };
    const SHAPE_BOUNDING: std::ffi::c_int = 0;
    const SHAPE_INPUT: std::ffi::c_int = 2;
    const SHAPE_SET: std::ffi::c_int = 0;
    const UNSORTED: std::ffi::c_int = 0;
    unsafe {
        let dpy = (fns.open_display)(std::ptr::null());
        if dpy.is_null() {
            return RegionResult::Retry;
        }
        let ptr = if rects.is_empty() {
            std::ptr::null()
        } else {
            rects.as_ptr()
        };
        let len = rects.len().min(i32::MAX as usize) as std::ffi::c_int;
        combine_rects(
            dpy,
            xid as std::ffi::c_ulong,
            SHAPE_BOUNDING,
            0,
            0,
            ptr,
            len,
            SHAPE_SET,
            UNSORTED,
        );
        combine_rects(
            dpy,
            xid as std::ffi::c_ulong,
            SHAPE_INPUT,
            0,
            0,
            ptr,
            len,
            SHAPE_SET,
            UNSORTED,
        );
        (fns.flush)(dpy);
        (fns.close_display)(dpy);
    }
    if let Ok(mut g) = cache.lock() {
        if g.len() >= 16 && !g.contains_key(&xid) {
            g.clear();
        }
        g.insert(xid, rects.to_vec());
    }
    RegionResult::Submitted
}

#[cfg(all(test, target_os = "linux"))]
mod linux_shape_tests {
    use super::*;

    #[test]
    fn rounded_rect_scanlines_covers_full_height_and_tapers_corners() {
        let rects = rounded_rect_scanlines(2, 2, 318, 102, 12);
        assert_eq!(rects.len(), 25); // 12 top + 1 middle + 12 bottom
        // Top-most scanline should be narrower than middle body
        assert!(rects[0].width < rects[12].width);
        assert_eq!(rects[12].x, 2);
        assert_eq!(rects[12].y, 14);
        assert_eq!(rects[12].width, 316);
        assert_eq!(rects[12].height, 76);
        // Bottom scanline mirrors top scanline width
        assert_eq!(rects[0].width, rects[13].width);
    }

    #[test]
    fn rounded_rect_scanlines_handles_zero_and_degenerate() {
        assert!(rounded_rect_scanlines(10, 10, 10, 50, 8).is_empty());
        let plain = rounded_rect_scanlines(0, 0, 100, 40, 0);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0], XRectangle { x: 0, y: 0, width: 100, height: 40 });
    }
}
