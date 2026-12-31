//! Windows game mode. Screen coordinates are physical pixels. All regions kept
//! across requests are relative to the captured window, never desktop coordinates.
mod capture;
mod diagnostics;
mod guard;
pub(crate) use guard::desktop_blocked;
mod hud;
mod lookup;
mod session;

pub(crate) use session::{active, handle_mouse, route};
pub use session::{handle_input, start};

use crate::core::config::{GameCapture, GameConfig};
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Area {
    fn fits(self, w: i32, h: i32) -> bool {
        self.x >= 0
            && self.y >= 0
            && self.w > 0
            && self.h > 0
            && self.w <= w - self.x
            && self.h <= h - self.y
    }

    fn window(hwnd: isize) -> Option<Self> {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        // WGC excludes invisible resize borders on windowed games.
        unsafe {
            if DwmGetWindowAttribute(
                hwnd as _,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                std::ptr::addr_of_mut!(rect).cast(),
                std::mem::size_of::<RECT>() as u32,
            ) < 0
                && GetWindowRect(hwnd as _, &mut rect) == 0
            {
                return None;
            }
        }
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        (w > 0 && h > 0).then_some(Self {
            x: rect.left,
            y: rect.top,
            w,
            h,
        })
    }

    fn region(self, start: (i32, i32), end: (i32, i32)) -> Option<Self> {
        let x = (start.0.min(end.0) - self.x).clamp(0, self.w);
        let y = (start.1.min(end.1) - self.y).clamp(0, self.h);
        let w = (start.0.max(end.0) - self.x).clamp(0, self.w) - x;
        let h = (start.1.max(end.1) - self.y).clamp(0, self.h) - y;
        (w >= 4 && h >= 4).then_some(Self { x, y, w, h })
    }
}

fn foreground() -> (isize, u32) {
    let mut pid = 0;
    let hwnd = unsafe { GetForegroundWindow() };
    if !hwnd.is_null() {
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    }
    (hwnd as isize, pid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    hwnd: isize,
    pid: u32,
    bounds: Area,
}

impl Target {
    fn detect(game: &GameConfig) -> Option<Self> {
        if !game.enabled {
            return None;
        }
        let (hwnd, pid) = foreground();
        if pid == 0 || !game.matches(&crate::platform::active_app_name()?) {
            return None;
        }
        let bounds = Area::window(hwnd)?;
        (foreground() == (hwnd, pid)).then_some(Self { hwnd, pid, bounds })
    }

    fn current(self) -> bool {
        foreground() == (self.hwnd, self.pid) && Area::window(self.hwnd) == Some(self.bounds)
    }

    fn capture(self, area: Area, backend: GameCapture) -> Result<image::RgbImage, String> {
        let result = match backend {
            GameCapture::Dxgi => capture::dxgi(self, area),
            GameCapture::Wgc => capture::wgc(self, area),
        };
        result.map_err(|err| {
            crate::core::log::info("game", &format!("{backend:?}: {:?}", err.code()));
            match backend {
                GameCapture::Dxgi => "DXGI 捕获失败，请确认选区在同一横屏内且无遮挡，或改用 WGC",
                GameCapture::Wgc => "WGC 捕获失败，请尝试无边框窗口或改用 DXGI",
            }
            .to_string()
        })
    }
}

#[test]
fn reverse_drag_is_clipped_and_relative_to_the_game() {
    let window = Area {
        x: -1920,
        y: 50,
        w: 1920,
        h: 1080,
    };
    let region = window.region((-30, 1200), (-2000, 900)).unwrap();
    assert_eq!(
        region,
        Area {
            x: 0,
            y: 850,
            w: 1890,
            h: 230
        }
    );
    assert!(region.fits(1920, 1080));
    assert!(!region.fits(1280, 720));
    assert!(window.region((10, 90), (150, 250)).is_none());
    assert!(window.region((-100, 70), (-99, 71)).is_none());
}
