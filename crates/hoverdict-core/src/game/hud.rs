//! A non-interactive, click-through HUD owned by the game worker thread.
use super::Area;
use std::{cell::RefCell, mem::zeroed, ptr::null_mut};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::WindowsAndMessaging::*,
    },
};

thread_local! {
    // Keep translations out of the window title and never pass Rust pointers to Win32.
    static CAPTION: RefCell<(Vec<u16>, i32)> = const { RefCell::new((Vec::new(), 0)) };
}

const STYLE: u32 = WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
const FORMAT: u32 = DT_WORDBREAK | DT_NOPREFIX | DT_CENTER;

unsafe fn draw(dc: HDC, rect: &mut RECT, text: &[u16], size: i32, flags: u32) {
    let font = CreateFontW(
        -size,
        0,
        0,
        0,
        FW_SEMIBOLD as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        w!("Microsoft YaHei UI"),
    );
    let old = SelectObject(dc, font);
    DrawTextW(dc, text.as_ptr(), text.len() as i32, rect, FORMAT | flags);
    SelectObject(dc, old);
    DeleteObject(font);
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rect: RECT = zeroed();
            GetClientRect(hwnd, &mut rect);
            CAPTION.with_borrow(|(text, size)| {
                let brush = GetStockObject(DC_BRUSH);
                if text.is_empty() {
                    SetDCBrushColor(dc, 0x00ffd248);
                    FillRect(dc, &rect, brush);
                } else {
                    SetDCBrushColor(dc, 0x00231912);
                    FillRect(dc, &rect, brush);
                    SetTextColor(dc, 0x00ffffff);
                    SetBkMode(dc, TRANSPARENT as i32);
                    rect.left += 14;
                    rect.right -= 14;
                    rect.top += 9;
                    rect.bottom -= 9;
                    draw(dc, &mut rect, text, *size, DT_END_ELLIPSIS);
                }
            });
            EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub(super) struct Hud(HWND);

impl Hud {
    pub fn new() -> Option<Self> {
        // SAFETY: this worker alone owns and pumps the HWND until Drop.
        unsafe {
            let name = w!("HoverDict.GameHud");
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: name,
                ..zeroed()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                STYLE,
                name,
                null_mut(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            );
            (!hwnd.is_null()).then_some(Self(hwnd))
        }
    }

    pub fn pump(&self) {
        unsafe {
            let mut msg: MSG = zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    pub fn hide(&self) {
        unsafe { ShowWindow(self.0, SW_HIDE) };
        CAPTION.with_borrow_mut(|(text, _)| text.clear());
    }

    fn show(&self, area: Area, alpha: u8) {
        unsafe {
            SetLayeredWindowAttributes(self.0, 0, alpha, LWA_ALPHA);
            SetWindowPos(
                self.0,
                HWND_TOPMOST,
                area.x,
                area.y,
                area.w,
                area.h,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
            InvalidateRect(self.0, null_mut(), 0);
            UpdateWindow(self.0);
        }
    }

    pub fn selection(&self, bounds: Area, area: Area) {
        CAPTION.with_borrow_mut(|(text, _)| text.clear());
        self.show(
            Area {
                x: bounds.x + area.x,
                y: bounds.y + area.y,
                ..area
            },
            82,
        );
    }

    pub fn caption(&self, bounds: Area, pointer: Option<(i32, i32)>, message: &str) {
        if bounds.w < 160 || bounds.h < 80 {
            return;
        }
        let size = (bounds.h / 45).clamp(18, 40);
        let max_width = (bounds.w * 4 / 5).min(size * if pointer.is_some() { 19 } else { 38 });
        let text: Vec<_> = crate::core::text::truncate_chars(message, 600)
            .encode_utf16()
            .collect();
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: max_width,
            bottom: 0,
        };
        unsafe {
            let dc = GetDC(self.0);
            draw(dc, &mut rect, &text, size, DT_CALCRECT);
            ReleaseDC(self.0, dc);
        }
        let w = rect.right.clamp(60, max_width) + 28;
        let h = rect.bottom.max(size).min(bounds.h / 2) + 18;
        let (x, y) = match pointer {
            Some((px, py)) => (
                (px + 16).clamp(bounds.x, bounds.x + bounds.w - w),
                if py + 24 + h <= bounds.y + bounds.h {
                    py + 24
                } else {
                    (py - h - 12).max(bounds.y)
                },
            ),
            None => (
                bounds.x + (bounds.w - w) / 2,
                bounds.y + bounds.h * 9 / 10 - h,
            ),
        };
        CAPTION.with_borrow_mut(|slot| *slot = (text, size));
        self.show(Area { x, y, w, h }, 232);
    }
}

impl Drop for Hud {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

#[test]
fn hud_is_never_activatable_or_interactive() {
    let hud = Hud::new().expect("create a hidden Windows game caption");
    let required = WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
    let style = unsafe { GetWindowLongW(hud.0, GWL_EXSTYLE) } as u32;
    assert_eq!(style & required, required);
    assert_eq!(
        unsafe { SendMessageW(hud.0, WM_MOUSEACTIVATE, 0, 0) },
        MA_NOACTIVATE as isize
    );
    assert_eq!(
        unsafe { SendMessageW(hud.0, WM_NCHITTEST, 0, 0) },
        HTTRANSPARENT as isize
    );
    assert_eq!(unsafe { IsWindowVisible(hud.0) }, 0);
}
