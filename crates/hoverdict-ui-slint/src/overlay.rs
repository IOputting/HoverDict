//! Controller for the in-place OCR/selection translation overlay (`OverlayWindow`).

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoverdict_core::controller;
use hoverdict_core::ui_host::{
    AppContext, OverlayBlockData, OverlayBlockUpdate, OverlayStatePayload, WindowId,
};
use slint::{Color, ComponentHandle, ModelRc, VecModel};

use crate::{OverlayBlockItem, OverlayWindow};

struct OverlayInner {
    seq: u64,
    original: String,
    content_w: f64,
    content_h: f64,
    pinned: bool,
    blocks: Vec<(OverlayBlockData, Option<String>)>, // (block, error)
}

impl Default for OverlayInner {
    fn default() -> Self {
        Self {
            seq: 0,
            original: String::new(),
            content_w: 320.0,
            content_h: 120.0,
            pinned: false,
            blocks: Vec::new(),
        }
    }
}

pub struct OverlayController {
    inner: Arc<Mutex<OverlayInner>>,
}

impl OverlayController {
    pub fn attach(win: &OverlayWindow, ctx: Arc<AppContext>) -> Self {
        let inner = Arc::new(Mutex::new(OverlayInner::default()));

        {
            let ctx_c = Arc::clone(&ctx);
            win.on_internal_click(move || {
                controller::mark_internal_click(&ctx_c, "overlay");
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_copy_all_clicked(move || {
                let all = inner_c
                    .lock()
                    .map(|g| {
                        g.blocks
                            .iter()
                            .map(|(b, _)| b.text.trim())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                if !all.is_empty() {
                    controller::copy_text(all);
                    if let Some(w) = weak.upgrade() {
                        w.set_copy_flashed(true);
                        let weak_c = weak.clone();
                        hoverdict_core::runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(900)).await;
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak_c.upgrade() {
                                    w.set_copy_flashed(false);
                                }
                            });
                        });
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            win.on_open_in_mini_clicked(move || {
                let query = inner_c
                    .lock()
                    .map(|g| {
                        if !g.original.trim().is_empty() {
                            g.original.clone()
                        } else {
                            g.blocks
                                .iter()
                                .map(|(b, _)| b.text.trim())
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("\n")
                        }
                    })
                    .unwrap_or_default();
                controller::set_overlay_pinned(&ctx_c, false);
                if !query.is_empty() {
                    controller::open_window(&ctx_c, WindowId::Mini, Some(query));
                }
                controller::hide_window(&ctx_c, WindowId::Overlay);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_toggle_pin_clicked(move || {
                let pinned = inner_c
                    .lock()
                    .map(|mut g| {
                        g.pinned = !g.pinned;
                        g.pinned
                    })
                    .unwrap_or(false);
                controller::set_overlay_pinned(&ctx_c, pinned);
                if let Some(w) = weak.upgrade() {
                    w.set_pinned(pinned);
                }
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_close_clicked(move || {
                controller::set_overlay_pinned(&ctx_c, false);
                controller::hide_window(&ctx_c, WindowId::Overlay);
            });
        }
        {
            let weak = win.as_weak();
            win.on_peek_changed(move |_p| {
                if let Some(w) = weak.upgrade() {
                    w.window().request_redraw();
                }
            });
        }

        Self { inner }
    }

    pub fn apply_state(&self, win: &OverlayWindow, payload: OverlayStatePayload) {
        {
            let Ok(mut g) = self.inner.lock() else { return };
            g.seq = payload.seq;
            g.original = payload.original;
            g.content_w = payload.content_w.max(40.0);
            g.content_h = payload.content_h.max(24.0);
            g.pinned = false;
            g.blocks = payload.blocks.into_iter().map(|b| (b, None)).collect();
        }
        win.set_overlay_dark(payload.dark);
        win.set_space_peeking(false);
        win.set_eye_peeking(false);
        win.set_pinned(false);
        win.set_content_x(payload.content_x as f32);
        win.set_content_y(payload.content_y as f32);
        win.set_content_w(payload.content_w as f32);
        win.set_content_h(payload.content_h as f32);
        let tools_pos = match payload.tools_pos {
            "bottom" => 1,
            "inside" => 2,
            _ => 0,
        };
        win.set_tools_pos(tools_pos);
        self.sync_blocks(win);
        win.invoke_focus_root();
        win.window().request_redraw();
    }

    pub fn apply_block_update(&self, win: &OverlayWindow, upd: OverlayBlockUpdate) {
        let updated = {
            let Ok(mut g) = self.inner.lock() else { return };
            if g.seq != upd.seq {
                return;
            }
            if let Some((blk, err_slot)) = g.blocks.iter_mut().find(|(b, _)| b.idx == upd.idx) {
                blk.loading = false;
                blk.text = upd.text;
                *err_slot = upd.error;
                true
            } else {
                false
            }
        };
        if updated {
            self.sync_blocks(win);
        }
    }

    pub fn set_peeking(&self, win: &OverlayWindow, peeking: bool) {
        win.set_space_peeking(peeking);
        win.window().request_redraw();
    }

    pub fn refit_blocks(&self, win: &OverlayWindow) {
        self.sync_blocks(win);
    }

    fn sync_blocks(&self, win: &OverlayWindow) {
        let Ok(g) = self.inner.lock() else { return };
        let items: Vec<OverlayBlockItem> = g
            .blocks
            .iter()
            .map(|(b, err)| {
                let w_px = (b.w * g.content_w).max(20.0);
                let h_px = (b.h * g.content_h).max(14.0);
                let has_error = err.is_some() && b.text.trim().is_empty();
                let display_text = if has_error {
                    err.clone().unwrap_or_default()
                } else {
                    b.text.clone()
                };
                let (font_px, center_v) = fit_block_font(&display_text, w_px, h_px, b.lines);
                let raw_bg = parse_css_color(
                    &b.bg,
                    if b.dark {
                        Color::from_rgb_u8(26, 30, 40)
                    } else {
                        Color::from_rgb_u8(255, 255, 255)
                    },
                );
                // Never collide with Windows LWA_COLORKEY (#010203)
                let bg = if raw_bg.red() == 1 && raw_bg.green() == 2 && raw_bg.blue() == 3 {
                    Color::from_rgb_u8(2, 2, 3)
                } else {
                    raw_bg
                };
                OverlayBlockItem {
                    idx: b.idx as i32,
                    x_pct: b.x as f32,
                    y_pct: b.y as f32,
                    w_pct: b.w as f32,
                    h_pct: b.h as f32,
                    bg,
                    fg: parse_css_color(&b.fg, if b.dark { Color::from_rgb_u8(241, 245, 249) } else { Color::from_rgb_u8(15, 23, 42) }),
                    text: display_text.into(),
                    original: b.original.clone().into(),
                    loading: b.loading,
                    has_error,
                    font_size: font_px,
                    center_v,
                }
            })
            .collect();
        win.set_blocks(ModelRc::from(Rc::new(VecModel::from(items))));
    }
}

/// Binary-search font size in 0.5px steps (8.5..=hi) matching the original overlay.js algorithm.
fn fit_block_font(text: &str, w_px: f64, h_px: f64, lines_hint: usize) -> (f32, bool) {
    let lines = lines_hint.max(1) as f64;
    let line_h = h_px / lines;
    let hi = ((line_h * 0.72 * 2.0).round() / 2.0).clamp(11.0, 36.0);
    let center_v = lines_hint <= 1 && h_px < 54.0;
    if text.trim().is_empty() {
        return (hi as f32, center_v);
    }

    let avail_w = (w_px - 8.0).max(16.0);
    let avail_h = (h_px - 2.0).max(12.0);

    let fits = |fs: f64| -> bool {
        let mut total_lines = 0usize;
        for para in text.split('\n') {
            let units: f64 = para
                .chars()
                .map(|c| if c.is_ascii() { 0.56 } else { 1.02 })
                .sum();
            let line_w = units * fs;
            let wrapped = (line_w / avail_w).ceil().max(1.0) as usize;
            total_lines += wrapped;
        }
        (total_lines as f64) * fs * 1.32 <= avail_h
    };

    if fits(hi) {
        return (hi as f32, center_v);
    }
    let mut lo = 8.5;
    let mut best = lo;
    let mut upper = hi;
    for _ in 0..9 {
        let mid = ((lo + upper) * 0.5 * 2.0).floor() / 2.0;
        if mid <= lo {
            break;
        }
        if fits(mid) {
            best = mid;
            lo = mid;
        } else {
            upper = mid;
        }
    }
    (best as f32, center_v)
}

fn parse_css_color(raw: &str, fallback: Color) -> Color {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return Color::from_rgb_u8(r, g, b);
            }
        }
    }
    if let Some(inner) = s.strip_prefix("rgb(").and_then(|x| x.strip_suffix(')')) {
        let parts: Vec<u8> = inner
            .split(',')
            .filter_map(|p| p.trim().parse::<u8>().ok())
            .collect();
        if parts.len() == 3 {
            return Color::from_rgb_u8(parts[0], parts[1], parts[2]);
        }
    }
    fallback
}
