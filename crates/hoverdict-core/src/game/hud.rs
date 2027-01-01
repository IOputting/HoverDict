//! A non-interactive, click-through HUD owned by the game worker thread.
mod paint;
use super::{diagnostics::Trace, Area};
use crate::flows::game_overlay::Block;
use paint::{Content, KEY};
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
    static CONTENT: RefCell<Content> = const { RefCell::new(Content::Empty) };
}

const STYLE: u32 =
    WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST;
const NO_FOCUS: u32 = SWP_NOACTIVATE | SWP_NOOWNERZORDER;
const CHECK_INTERVAL: Duration = Duration::from_millis(250);

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rect: RECT = zeroed();
            GetClientRect(hwnd, &mut rect);
            CONTENT.with_borrow(|content| paint::render(dc, rect, content));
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
    dark: bool,
    size: i32,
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
                dark: false,
                size: 14,
            })
        }
    }

    pub fn set_theme(&mut self, dark: bool, font_size: u32) {
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(self.game) };
        self.dark = dark;
        self.size = (font_size.clamp(12, 20) * dpi.clamp(96, 288) / 96) as i32;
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
        CONTENT.set(Content::Empty);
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

    fn show(&mut self, area: Area, content: Content) {
        CONTENT.set(content);
        // Create the HUD in the topmost band. Moving it (especially on every
        // drag event) must not renegotiate the z-order or activate a window.
        unsafe {
            if SetLayeredWindowAttributes(self.hwnd, KEY, 255, LWA_COLORKEY) == 0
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
        let size = self.size * 4 / 5;
        let extra = if area.y >= size * 2 && area.w >= size * 8 {
            size * 2
        } else {
            0
        };
        self.show(
            Area {
                x: bounds.x + area.x,
                y: bounds.y + area.y - extra,
                w: area.w,
                h: area.h + extra,
            },
            Content::Selection { size, extra },
        );
    }

    pub fn overlay(&mut self, bounds: Area, area: Area, blocks: Vec<Block>) {
        if !area.fits(bounds.w, bounds.h) {
            self.hide();
            return;
        }
        self.show(
            Area {
                x: bounds.x + area.x,
                y: bounds.y + area.y,
                ..area
            },
            Content::Blocks(blocks),
        );
    }

    pub fn caption(&mut self, bounds: Area, pointer: Option<(i32, i32)>, message: &str) {
        if bounds.w < 160 || bounds.h < 80 {
            return;
        }
        let size = self.size.min(bounds.w / 9).min(bounds.h / 4);
        let max_width = (bounds.w - 4 * size).min(size * if pointer.is_some() { 20 } else { 38 });
        let text: Vec<_> = crate::core::text::truncate_chars(message, 600)
            .encode_utf16()
            .collect();
        let (tw, th) = unsafe {
            let dc = GetDC(self.hwnd);
            let measured = paint::measure(dc, &text, max_width, size, false);
            ReleaseDC(self.hwnd, dc);
            measured
        };
        let w = tw.clamp(size, max_width) + size * 4;
        let h = th.max(size).min(bounds.h / 2) + size * 3 / 2;
        let (x, y) = match pointer {
            Some((px, py)) => (
                (px + size).clamp(bounds.x, bounds.x + bounds.w - w),
                if py + size + h <= bounds.y + bounds.h {
                    py + size
                } else {
                    (py - h - size / 2).max(bounds.y)
                },
            ),
            None => (
                bounds.x + (bounds.w - w) / 2,
                bounds.y + bounds.h * 9 / 10 - h,
            ),
        };
        self.show(
            Area { x, y, w, h },
            Content::Caption {
                text,
                size,
                dark: self.dark,
            },
        );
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
    let crop = Area {
        x: 30,
        y: 40,
        w: 225,
        h: 92,
    };
    hud.overlay(
        Area {
            x: 102,
            y: 76,
            ..bounds
        },
        crop,
        vec![Block {
            rect: [5, 10, 100, 26],
            line_height: 22,
            bg: "#112233".into(),
            fg: "#ffffff".into(),
            bold: false,
            text: "继续".into(),
        }],
    );
    let mut actual: RECT = unsafe { zeroed() };
    assert_ne!(unsafe { GetWindowRect(hud.hwnd, &mut actual) }, 0);
    assert_eq!(
        (actual.left, actual.top, actual.right, actual.bottom),
        (132, 116, 357, 208)
    );
    assert!(hud.ready() && hud.above_game());
    assert_ne!(unsafe { GetForegroundWindow() }, hud.hwnd);
    hud.hide();
    hud.caption(bounds, Some((10, 10)), "Result");
    assert!(hud.ready() && hud.above_game());
    assert_ne!(unsafe { GetForegroundWindow() }, hud.hwnd);
    hud.hide();
}
