//! GUI-agnostic host abstraction (`UiHost`) and strongly-typed UI events.
//! All business logic in `hoverdict-core` interacts with the GUI exclusively through this trait.

use std::sync::Arc;

use crate::core::config::AppConfig;
use crate::geometry::MonitorRect;
use crate::platform::detect_system_dark_mode;
use crate::platform::tts::stop_speaking;
use crate::services::TranslationResult;
#[cfg(target_os = "linux")]
use crate::state::SnipGeom;
use crate::state::{AppState, ThemeInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowId {
    Mini,
    Pop,
    Hover,
    Overlay,
    Settings,
}

impl WindowId {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Mini => "mini",
            Self::Pop => "pop",
            Self::Hover => "hover",
            Self::Overlay => "overlay",
            Self::Settings => "settings",
        }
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

#[derive(Clone, Debug)]
pub enum HoverStatePayload {
    Focusing,
    NeedAuth {
        title: Option<String>,
        message: Option<String>,
    },
    Miss {
        message: Option<String>,
    },
    Loading {
        word: String,
    },
    Result {
        word: String,
        corrected_from: Option<String>,
        result: Box<TranslationResult>,
    },
}

#[derive(Clone, Debug)]
pub struct OverlayBackdrop {
    pub width: u32,
    pub height: u32,
    /// Packed RGB8 pixels (`width * height * 3`), pre-feathered into the original capture
    /// so it blends seamlessly on opaque software-rendered popup surfaces.
    pub rgb: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct OverlayBlockData {
    pub idx: usize,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Safe obstacle-free uniform-background expansion margins `[left, top, right, bottom]`
    /// in normalized `[0, 1]` coordinates, precomputed from the screenshot before dropping RGB.
    pub safe_expand: [f64; 4],
    pub lines: usize,
    /// Normalized average source OCR line height (`avg_line_h / img_h`); `0.0` disables capping.
    pub line_h_norm: f64,
    pub bg: String,
    pub fg: String,
    pub dark: bool,
    pub bold: bool,
    pub backdrop: Option<OverlayBackdrop>,
    pub text: String,
    pub loading: bool,
    /// When `true`, this block represents a detected QR code overlay card rather than
    /// translated OCR text.
    pub is_qr: bool,
    /// Validated `http://` or `https://` target URL for clickable QR cards.
    pub link_url: Option<String>,
}

#[derive(Clone, Debug)]
pub struct OverlayStatePayload {
    pub seq: u64,
    pub dark: bool,
    pub original: String,
    pub status_text: String,
    pub content_x: f64,
    pub content_y: f64,
    pub content_w: f64,
    pub content_h: f64,
    pub tools_pos: &'static str,
    pub is_selection: bool,
    pub pinned: bool,
    pub truncated_blocks: usize,
    pub blocks: Vec<OverlayBlockData>,
}

#[derive(Clone, Debug)]
pub struct OverlayBlockUpdate {
    pub seq: u64,
    pub idx: usize,
    pub text: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum UiEvent {
    ThemeChanged(ThemeInfo),
    ConfigChanged,
    ShowToast {
        message: String,
        active: bool,
    },
    TranslateResult(TranslationResult),
    SetMiniQuery(String),
    PopShow,
    HoverState {
        seq: u64,
        payload: HoverStatePayload,
    },
    HoverRelease,
    OverlayState(OverlayStatePayload),
    OverlayBlockUpdate(OverlayBlockUpdate),
    OverlayPeek(bool),
    VocabUpdated,
    HistoryUpdated,
    HistoryCleared,
}

pub trait UiHost: Send + Sync + 'static {
    fn show_managed_window(&self, id: WindowId);
    fn hide_window(&self, id: WindowId);
    fn hide_mini(&self);
    fn toggle_mini(&self);
    fn destroy_window(&self, id: WindowId);
    fn is_window_visible(&self, id: WindowId) -> bool;
    fn is_window_focused(&self, id: WindowId) -> bool;
    fn is_window_minimized(&self, id: WindowId) -> bool;
    /// Returns `(outer_x, outer_y, outer_w, outer_h, scale_factor)` in physical pixels (or logical points on macOS).
    fn window_outer_rect(&self, id: WindowId) -> Option<(i32, i32, i32, i32, f64)>;
    fn show_popup_at(&self, id: WindowId, px: i32, py: i32);
    fn show_overlay_rect(&self, rx: i32, ry: i32, rw: i32, rh: i32) -> OverlayLayout;
    fn resize_hover_height(&self, logical_h: u32);
    #[cfg(target_os = "linux")]
    fn open_snip_windows(
        &self,
        session_id: u64,
        frames: Vec<Arc<image::RgbImage>>,
        geoms: Vec<SnipGeom>,
    ) -> usize;
    #[cfg(target_os = "linux")]
    fn destroy_snip_windows(&self);
    fn available_monitors(&self) -> Vec<MonitorRect>;
    fn emit(&self, event: UiEvent);
    fn quit(&self);
}

/// Shared application handle passed across `hoverdict-core` flows and controllers.
pub struct AppContext {
    pub state: Arc<AppState>,
    pub ui: Arc<dyn UiHost>,
}

impl AppContext {
    pub fn new(state: Arc<AppState>, ui: Arc<dyn UiHost>) -> Arc<Self> {
        Arc::new(Self { state, ui })
    }

    pub fn query_in_mini(&self, text: &str) {
        self.ui.show_managed_window(WindowId::Mini);
        self.ui.emit(UiEvent::SetMiniQuery(text.to_string()));
    }

    pub fn emit_hover_state(&self, seq: u64, payload: HoverStatePayload) {
        self.ui.emit(UiEvent::HoverState { seq, payload });
    }

    pub fn emit_overlay_state(&self, payload: OverlayStatePayload) {
        self.ui.emit(UiEvent::OverlayState(payload));
    }

    pub fn emit_overlay_block_update(&self, payload: OverlayBlockUpdate) {
        self.ui.emit(UiEvent::OverlayBlockUpdate(payload));
    }

    pub fn maybe_stop_tts(&self) {
        if self.state.config_snapshot().stop_tts_on_hide {
            stop_speaking();
        }
    }

    pub fn destroy_window(&self, id: WindowId) {
        match id {
            WindowId::Overlay => self.state.overlay.reset(),
            WindowId::Hover => {
                self.state.hover.cancel();
                self.maybe_stop_tts();
            }
            WindowId::Settings => crate::platform::hotkeys::set_hotkey_recording(false),
            _ => {}
        }
        self.ui.destroy_window(id);
    }

    pub fn hide_popup_windows_for_capture(&self) -> bool {
        let mut hid_any = false;
        for id in [
            WindowId::Mini,
            WindowId::Pop,
            WindowId::Hover,
            WindowId::Overlay,
        ] {
            if self.ui.is_window_visible(id) {
                hid_any = true;
                match id {
                    WindowId::Mini => self.ui.hide_mini(),
                    WindowId::Hover => {
                        self.state.hover.cancel();
                        self.maybe_stop_tts();
                        self.ui.hide_window(WindowId::Hover);
                    }
                    WindowId::Overlay => {
                        self.state.overlay.reset();
                        self.ui.destroy_window(WindowId::Overlay);
                    }
                    _ => self.ui.hide_window(id),
                }
            }
        }
        // Also cancel any in-flight hover lookup even if the card is not yet visible.
        if !self.state.hover.editing.load(std::sync::atomic::Ordering::SeqCst) {
            self.state.hover.cancel();
        }
        hid_any
    }

    pub fn cleanup_on_exit(&self) {
        crate::core::cache::flush_hover_word_cache();
        crate::core::vocab::flush_pending_writes();
        crate::platform::ocr::shutdown_platform_ocr();
        self.state.capturer.stop();
    }

    pub fn shutdown_and_quit(&self) {
        // The UI may keep a failed draft open. main cleans up after a committed exit.
        self.ui.quit();
    }
}

pub fn resolve_dark(cfg: &AppConfig) -> bool {
    match cfg.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => detect_system_dark_mode(),
    }
}

pub fn compute_overlay_layout(
    monitors: &[MonitorRect],
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
) -> (i32, i32, i32, i32, OverlayLayout) {
    let cw = rw.clamp(1, 7680);
    let ch = rh.clamp(1, 4320);
    let picked = crate::geometry::pick_monitor_rect(monitors, rx + cw / 2, ry + ch / 2);
    let (mon_x, mon_y, mon_w, mon_h, coord_scale, is_primary) = if let Some(m) = picked {
        let cs = crate::geometry::platform_coord_scale(m.scale);
        (m.work_x, m.work_y, m.work_w, m.work_h, cs, m.is_primary)
    } else {
        (rx, ry, cw.max(1920), ch.max(1080), 1.0, true)
    };

    // Preserve the exact captured origin `(rx, ry)` so cross-monitor selections,
    // negative secondary-monitor coordinates, and taskbar-adjacent captures never
    // shift off their underlying pixels. Only toolbar placement uses work-area bounds.
    let gutter_h = (32.0 * coord_scale).round() as i32;
    // Reserve enough width for status pill + 6px gap + 146px toolbar + margins so they never overlap;
    // unused transparent area is clipped away by `apply_overlay_region`.
    let min_win_w = (286.0 * coord_scale).round() as i32;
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
    let mut win_x = if picked.is_some() && rx + win_w > mon_x + mon_w {
        (mon_x + mon_w - win_w).max(mon_x).min(rx)
    } else {
        rx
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

    (win_x, win_y, win_w.clamp(40, 7680), win_h.clamp(24, 4320), layout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_mon(x: i32, y: i32, w: i32, h: i32, work_h: i32, scale: f64, is_primary: bool) -> MonitorRect {
        MonitorRect {
            x,
            y,
            w,
            h,
            work_x: x,
            work_y: y,
            work_w: w,
            work_h,
            scale,
            is_primary,
        }
    }

    #[test]
    fn compute_overlay_layout_preserves_cross_monitor_negative_and_taskbar_origins() {
        let mons = [
            mk_mon(0, 0, 1920, 1080, 1040, 1.0, true),
            mk_mon(1920, 0, 1920, 1080, 1040, 1.0, false),
        ];
        // Cross-monitor snip [1800, 100, 300, 200] whose center (1950) lies on the right monitor.
        let (wx, wy, ww, _wh, layout) = compute_overlay_layout(&mons, 1800, 100, 300, 200);
        let origin_x = wx as f64 + layout.content_x;
        let origin_y = wy as f64 + layout.content_y;
        assert!((origin_x - 1800.0).abs() < 1e-6, "cross-monitor origin shifted to {origin_x}");
        assert!((origin_y - 100.0).abs() < 1e-6, "origin_y shifted to {origin_y}");
        assert!(wx <= 1800 && wx + ww >= 2100);

        // Taskbar-overlapping snip on primary monitor must keep exact y=1050.
        let (wx2, wy2, _, _, layout2) = compute_overlay_layout(&mons, 200, 1050, 300, 30);
        assert!(((wx2 as f64 + layout2.content_x) - 200.0).abs() < 1e-6);
        assert!(((wy2 as f64 + layout2.content_y) - 1050.0).abs() < 1e-6);

        // Negative left-side secondary monitor.
        let left_mons = [
            mk_mon(-1920, 0, 1920, 1080, 1040, 1.0, false),
            mk_mon(0, 0, 1920, 1080, 1040, 1.0, true),
        ];
        let (wx3, wy3, _, _, layout3) = compute_overlay_layout(&left_mons, -400, 80, 300, 200);
        assert!(((wx3 as f64 + layout3.content_x) - (-400.0)).abs() < 1e-6);
        assert!(((wy3 as f64 + layout3.content_y) - 80.0).abs() < 1e-6);

        // Empty monitor list with negative coordinates must not clamp to (0, 0).
        let (wx4, wy4, _, _, layout4) = compute_overlay_layout(&[], -250, -120, 300, 150);
        assert!(((wx4 as f64 + layout4.content_x) - (-250.0)).abs() < 1e-6);
        assert!(((wy4 as f64 + layout4.content_y) - (-120.0)).abs() < 1e-6);
    }
}
