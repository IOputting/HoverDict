//! A non-interactive, click-through HUD owned by the game worker thread.
use super::{diagnostics::Trace, Area};
use std::{
    cell::RefCell,
    mem::zeroed,
    ptr::null_mut,
    time::{Duration, Instant},
};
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

const STYLE: u32 =
    WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST;
const NO_FOCUS: u32 = SWP_NOACTIVATE | SWP_NOOWNERZORDER;
const CHECK_INTERVAL: Duration = Duration::from_millis(250);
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

pub(super) struct Hud {
    hwnd: HWND,
    game: HWND,
    trace: Trace,
    last_check: Instant,
    above: Option<bool>,
}

impl Hud {
    pub fn new(game: isize, trace: Trace) -> Option<Self> {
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
            (!hwnd.is_null()).then_some(Self {
                hwnd,
                game: game as HWND,
                trace,
                last_check: Instant::now(),
                above: None,
            })
        }
    }

    pub fn pump(&mut self) {
        unsafe {
            let mut msg: MSG = zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if self.above.is_some() && self.last_check.elapsed() >= CHECK_INTERVAL {
            self.check_layer();
        }
    }

    pub fn hide(&mut self) {
        self.above = None;
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        CAPTION.with_borrow_mut(|(text, _)| text.clear());
    }

    pub fn ready(&self) -> bool {
        self.above == Some(true)
    }

    // SetWindowPos can succeed without lifting a background app over the game.
    // Check the actual order, bounding the walk in case windows change mid-query.
    fn above_game(&self) -> bool {
        unsafe {
            if IsWindowVisible(self.hwnd) == 0
                || GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST == 0
            {
                return false;
            }
            let mut window = self.game;
            for _ in 0..256 {
                window = GetWindow(window, GW_HWNDPREV);
                if window.is_null() {
                    break;
                }
                if window == self.hwnd {
                    return true;
                }
            }
            false
        }
    }

    fn check_layer(&mut self) {
        self.last_check = Instant::now();
        let mut above = self.above_game();
        // Some desktops apply the topmost flag and the z-order in separate steps.
        for _ in 0..2 {
            if above {
                break;
            }
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    NO_FOCUS | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
            }
            above = self.above_game();
        }
        if self.above != Some(above) {
            self.trace.record(if above {
                "hud.above_game"
            } else {
                "hud.obscured"
            });
            self.above = Some(above);
        }
    }

    fn show(&mut self, area: Area, alpha: u8) {
        // Create the HUD in the topmost band. Moving it (especially on every
        // drag event) must not renegotiate the z-order or activate a window.
        unsafe {
            if SetLayeredWindowAttributes(self.hwnd, 0, alpha, LWA_ALPHA) == 0
                || SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    area.x,
                    area.y,
                    area.w,
                    area.h,
                    SWP_SHOWWINDOW | SWP_NOZORDER | NO_FOCUS,
                ) == 0
            {
                self.trace.record("hud.show_failed");
                self.hide();
                return;
            }
            InvalidateRect(self.hwnd, null_mut(), 0);
            UpdateWindow(self.hwnd);
        }
        if self.above.is_none() || self.last_check.elapsed() >= CHECK_INTERVAL {
            self.check_layer();
        }
    }

    pub fn selection(&mut self, bounds: Area, area: Area) {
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

    pub fn caption(&mut self, bounds: Area, pointer: Option<(i32, i32)>, message: &str) {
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
            let dc = GetDC(self.hwnd);
            draw(dc, &mut rect, &text, size, DT_CALCRECT);
            ReleaseDC(self.hwnd, dc);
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
        unsafe { DestroyWindow(self.hwnd) };
    }
}

#[test]
fn hud_is_never_activatable_or_interactive() {
    let trace = Trace::new(&super::GameConfig::default());
    let hud = Hud::new(0, trace).expect("create a hidden Windows game caption");
    let required = WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST;
    let style = unsafe { GetWindowLongW(hud.hwnd, GWL_EXSTYLE) } as u32;
    assert_eq!(style & required, required);
    assert_eq!(
        unsafe { SendMessageW(hud.hwnd, WM_MOUSEACTIVATE, 0, 0) },
        MA_NOACTIVATE as isize
    );
    assert_eq!(
        unsafe { SendMessageW(hud.hwnd, WM_NCHITTEST, 0, 0) },
        HTTRANSPARENT as isize
    );
    assert_eq!(unsafe { IsWindowVisible(hud.hwnd) }, 0);
}

#[test]
fn prompt_selection_and_result_stay_above_a_native_window_without_activation() {
    let trace = Trace::new(&super::GameConfig::default());
    // A second, hidden window stands in for the game. Only touch test-owned HWNDs.
    let game = Hud::new(0, trace).unwrap();
    let demote = |hwnd| unsafe {
        assert_ne!(
            SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                NO_FOCUS | SWP_NOMOVE | SWP_NOSIZE
            ),
            0
        );
    };
    demote(game.hwnd);
    let mut hud = Hud::new(game.hwnd as isize, trace).unwrap();
    let bounds = Area {
        x: 0,
        y: 0,
        w: 800,
        h: 600,
    };
    hud.caption(bounds, None, "HoverDict");
    assert!(hud.ready() && hud.above_game());
    assert_ne!(unsafe { GetForegroundWindow() }, hud.hwnd);

    demote(hud.hwnd);
    assert!(!hud.above_game());
    hud.last_check -= CHECK_INTERVAL;
    hud.pump();
    assert!(hud.ready() && hud.above_game());
    hud.selection(
        bounds,
        Area {
            x: 10,
            y: 10,
            w: 60,
            h: 40,
        },
    );
    assert!(hud.above_game());
    hud.hide();
    assert!(!hud.ready() && !hud.above_game());
    hud.caption(bounds, Some((10, 10)), "Result");
    assert!(hud.ready() && hud.above_game());
    assert_ne!(unsafe { GetForegroundWindow() }, hud.hwnd);
    hud.hide();
}
