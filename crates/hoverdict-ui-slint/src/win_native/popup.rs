//! Only for frameless Hover, Pop and Overlay HWNDs. Winit can reapply its own
//! caption styles on visibility/size changes, even for undecorated windows.
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::InvalidateRect,
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const SUBCLASS_ID: usize = 1;

fn popup_style(style: u32) -> u32 {
    (style & !(WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX))
        | WS_POPUP
}

fn popup_ex_style(style: u32, activatable: bool, click_through: bool) -> u32 {
    let mut style = (style & !(WS_EX_APPWINDOW | WS_EX_WINDOWEDGE)) | WS_EX_TOOLWINDOW;
    if activatable {
        style &= !WS_EX_NOACTIVATE;
    } else {
        style |= WS_EX_NOACTIVATE;
    }
    if click_through {
        style |= WS_EX_TRANSPARENT;
    } else {
        style &= !WS_EX_TRANSPARENT;
    }
    style
}

unsafe extern "system" fn popup_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    flags: usize,
) -> LRESULT {
    let activatable = (flags & 1) != 0;
    let click_through = (flags & 2) != 0;
    match msg {
        // Slint owns every pixel, including the top row of buttons. On Windows 10/11
        // windows with SetWindowRgn, forwarding WM_NCACTIVATE to DefWindowProc (even
        // with lParam == -1) can trigger uxtheme to paint a classic inactive caption bar
        // (#D7E4F2) over the top row. Returning 1 allows activation state changes without
        // painting any non-client frame, and WM_NCCALCSIZE => 0 keeps the NC area empty.
        WM_NCCALCSIZE => return 0,
        WM_NCACTIVATE => return 1,
        WM_NCPAINT => return 0,
        WM_ERASEBKGND => return 1,
        WM_STYLECHANGING if lp != 0 => {
            // Windows supplies a writable STYLESTRUCT for this synchronous message.
            let change = &mut *(lp as *mut STYLESTRUCT);
            match wp as i32 {
                GWL_STYLE => change.styleNew = popup_style(change.styleNew),
                GWL_EXSTYLE => {
                    change.styleNew = popup_ex_style(change.styleNew, activatable, click_through);
                }
                _ => {}
            }
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(popup_proc), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

pub(super) fn configure(hwnd: HWND, activatable: bool) {
    configure_ex(hwnd, activatable, false);
}

pub(super) fn configure_click_through(hwnd: HWND) {
    configure_ex(hwnd, false, true);
}

fn configure_ex(hwnd: HWND, activatable: bool, click_through: bool) {
    // Called on the owning event-loop thread. The subclass stores only small bitflags,
    // never a pointer into a Slint component that may be dropped on hide.
    let flags = (activatable as usize) | ((click_through as usize) << 1);
    unsafe {
        // The same callback/id pair updates the existing mode in place.
        // GetWindowSubclass is not exported by name in comctl32 v5.
        if SetWindowSubclass(hwnd, Some(popup_proc), SUBCLASS_ID, flags) == 0 {
            hoverdict_core::core::log::error("ui", "Failed to install frameless popup handler");
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let next = popup_style(style);
        let next_ex = popup_ex_style(ex, activatable, click_through);
        if style != next {
            SetWindowLongW(hwnd, GWL_STYLE, next as i32);
        }
        if ex != next_ex {
            SetWindowLongW(hwnd, GWL_EXSTYLE, next_ex as i32);
        }
        // Editing changes only WS_EX_NOACTIVATE. Recalculating the frame on
        // every focus transition or move can overwrite an already painted row.
        if style != next || (ex ^ next_ex) & !WS_EX_NOACTIVATE != 0 {
            // DWMWA_WINDOW_CORNER_PREFERENCE and DWMWA_BORDER_COLOR.
            for (attr, value) in [(33, 1u32), (34, 0xffff_fffe)] {
                super::DwmSetWindowAttribute(
                    hwnd,
                    attr,
                    std::ptr::from_ref(&value).cast(),
                    std::mem::size_of_val(&value) as u32,
                );
            }
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_stays_frameless_across_style_rewrites_and_editing() {
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                320,
                144,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!hwnd.is_null());
            for editing in [false, true, true, false] {
                configure(hwnd, editing);
                SetWindowLongW(
                    hwnd,
                    GWL_STYLE,
                    (WS_OVERLAPPEDWINDOW | WS_CLIPSIBLINGS) as i32,
                );
                SetWindowLongW(hwnd, GWL_EXSTYLE, (WS_EX_APPWINDOW | WS_EX_TOPMOST) as i32);
                assert_eq!(SendMessageW(hwnd, WM_NCACTIVATE, editing as usize, 0), 1);
                assert_eq!(SendMessageW(hwnd, WM_NCCALCSIZE, 0, 0), 0);
                let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                assert_eq!(style & (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU), 0);
                assert_ne!(style & WS_POPUP, 0);
                assert_ne!(style & WS_CLIPSIBLINGS, 0);
                assert_eq!(ex & WS_EX_APPWINDOW, 0);
                assert_ne!(ex & WS_EX_TOOLWINDOW, 0);
                assert_eq!(ex & WS_EX_NOACTIVATE == 0, editing);
            }
            assert_ne!(DestroyWindow(hwnd), 0);
        }
    }
}
