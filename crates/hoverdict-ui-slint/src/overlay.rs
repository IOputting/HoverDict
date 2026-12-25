//! Controller for the in-place OCR/selection translation overlay (`OverlayWindow`).

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoverdict_core::controller;
use hoverdict_core::ui_host::{
    AppContext, OverlayBlockData, OverlayBlockUpdate, OverlayStatePayload, WindowId,
};
use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};

use crate::{OverlayBlockItem, OverlayWindow};

type NormRect = (f64, f64, f64, f64);
type BlockEntry = (OverlayBlockData, Option<String>, bool, NormRect);

struct OverlayInner {
    seq: u64,
    original: String,
    status_text: String,
    content_x: f64,
    content_y: f64,
    content_w: f64,
    content_h: f64,
    tools_pos: i32,
    is_selection: bool,
    pinned: bool,
    /// `(block, error, visible_fit, effective_rect_norm)`
    blocks: Vec<BlockEntry>,
}

impl Default for OverlayInner {
    fn default() -> Self {
        Self {
            seq: 0,
            original: String::new(),
            status_text: String::new(),
            content_x: 0.0,
            content_y: 0.0,
            content_w: 320.0,
            content_h: 120.0,
            tools_pos: 0,
            is_selection: false,
            pinned: false,
            blocks: Vec::new(),
        }
    }
}

pub struct OverlayController {
    inner: Arc<Mutex<OverlayInner>>,
    model: Rc<VecModel<OverlayBlockItem>>,
}

impl OverlayController {
    pub fn attach(win: &OverlayWindow, ctx: Arc<AppContext>) -> Self {
        let inner = Arc::new(Mutex::new(OverlayInner::default()));
        let model = Rc::new(VecModel::<OverlayBlockItem>::default());
        win.set_blocks(ModelRc::from(model.clone()));
        #[cfg(target_os = "linux")]
        win.set_external_space_peek(hoverdict_core::platform::hotkeys::has_evdev_access());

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
                            .map(|(b, _, _, _)| b.text.trim())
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
                                .map(|(b, _, _, _)| b.text.trim())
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
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_peek_changed(move |_p| {
                if let Some(w) = weak.upgrade() {
                    sync_overlay_region(&w, &inner_c);
                }
            });
        }

        Self { inner, model }
    }

    pub fn apply_state(&self, win: &OverlayWindow, payload: OverlayStatePayload) {
        let tools_pos = match payload.tools_pos {
            "bottom" => 1,
            "inside" => 2,
            _ => 0,
        };
        let status_text = if !payload.status_text.is_empty() {
            payload.status_text
        } else if !payload.blocks.is_empty() && payload.blocks.iter().any(|b| b.loading) {
            if payload.is_selection {
                "正在翻译…".into()
            } else {
                format!("正在翻译 0/{}", payload.blocks.len())
            }
        } else {
            String::new()
        };
        {
            let Ok(mut g) = self.inner.lock() else { return };
            g.seq = payload.seq;
            g.original = payload.original;
            g.status_text = status_text.clone();
            g.content_x = payload.content_x;
            g.content_y = payload.content_y;
            g.content_w = payload.content_w.max(1.0);
            g.content_h = payload.content_h.max(1.0);
            g.tools_pos = tools_pos;
            g.is_selection = payload.is_selection;
            g.pinned = false;
            g.blocks = payload
                .blocks
                .into_iter()
                .map(|b| {
                    let r = (b.x, b.y, b.w, b.h);
                    (b, None, false, r)
                })
                .collect();
        }
        win.global::<crate::Theme>().set_dark(payload.dark);
        win.set_space_peeking(false);
        win.set_eye_peeking(false);
        win.set_pinned(false);
        win.set_status_text(status_text.into());
        win.set_content_x(payload.content_x as f32);
        win.set_content_y(payload.content_y as f32);
        win.set_content_w(payload.content_w as f32);
        win.set_content_h(payload.content_h as f32);
        win.set_tools_pos(tools_pos);
        self.sync_blocks(win);
        sync_overlay_region(win, &self.inner);
        win.invoke_focus_root();
    }

    pub fn apply_block_update(&self, win: &OverlayWindow, upd: OverlayBlockUpdate) {
        let updated: Option<(usize, OverlayBlockItem, String)> = {
            let Ok(mut g) = self.inner.lock() else { return };
            if g.seq != upd.seq {
                return;
            }
            let content_w = g.content_w;
            let content_h = g.content_h;
            let is_selection = g.is_selection;
            let found = g
                .blocks
                .iter_mut()
                .enumerate()
                .find(|(_, (b, _, _, _))| b.idx == upd.idx)
                .map(|(row_idx, (blk, err_slot, vis_slot, eff_rect))| {
                    blk.loading = false;
                    blk.text = upd.text;
                    *err_slot = upd.error;
                    let (item, eff) =
                        build_block_item(blk, err_slot.as_deref(), content_w, content_h, is_selection);
                    *vis_slot = item.visible;
                    *eff_rect = eff;
                    (row_idx, item)
                });
            found.map(|(row_idx, item)| {
                let total = g.blocks.len();
                let done = g.blocks.iter().filter(|(b, _, _, _)| !b.loading).count();
                let hidden = g
                    .blocks
                    .iter()
                    .filter(|(b, _, vis, _)| !b.loading && !*vis)
                    .count();
                if done == total && hidden > 0 {
                    let mut hidden_err = 0usize;
                    let mut hidden_suppressed = 0usize;
                    let mut hidden_fit = 0usize;
                    for (b, err, vis, _) in &g.blocks {
                        if *vis {
                            continue;
                        }
                        if b.w <= 1e-4 || b.h <= 1e-4 {
                            hidden_suppressed += 1;
                        } else if err.is_some() || b.text.trim().is_empty() {
                            hidden_err += 1;
                        } else {
                            hidden_fit += 1;
                        }
                    }
                    hoverdict_core::core::log::info(
                        "overlay",
                        &format!(
                            "seq={} done={total} visible={} hidden_fit={hidden_fit} hidden_err={hidden_err} hidden_suppressed={hidden_suppressed}",
                            g.seq,
                            total.saturating_sub(hidden)
                        ),
                    );
                }
                let next_status = if done < total {
                    if is_selection {
                        "正在翻译…".into()
                    } else {
                        format!("正在翻译 {done}/{total}")
                    }
                } else if hidden > 0 && !is_selection {
                    format!("另有 {hidden} 处保留原图")
                } else {
                    String::new()
                };
                g.status_text = next_status.clone();
                (row_idx, item, next_status)
            })
        };
        if let Some((row_idx, item, next_status)) = updated {
            if row_idx < self.model.row_count() {
                self.model.set_row_data(row_idx, item);
            }
            win.set_status_text(next_status.into());
            sync_overlay_region(win, &self.inner);
        }
    }

    pub fn set_peeking(
        &self,
        win: &OverlayWindow,
        peeking: bool,
        target_rect: Option<(i32, i32, i32, i32)>,
    ) {
        win.set_space_peeking(peeking);
        #[cfg(target_os = "linux")]
        {
            if win.get_external_space_peek() {
                use slint::winit_030::WinitWindowAccessor;
                let _ = win.window().with_winit_window(|w| {
                    w.set_visible(!peeking);
                });
                if !peeking {
                    if let Some((wx, wy, ww, wh)) = target_rect {
                        crate::win_native::position_popup_window(
                            win.window(),
                            wx,
                            wy,
                            ww,
                            wh,
                            true,
                            true,
                        );
                        // Guard against GNOME Mutter overriding position ~20-35ms after remap.
                        let weak = win.as_weak();
                        let inner_c = Arc::clone(&self.inner);
                        hoverdict_core::runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(35)).await;
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak.upgrade() {
                                    if !w.get_space_peeking() {
                                        crate::win_native::position_popup_window(
                                            w.window(),
                                            wx,
                                            wy,
                                            ww,
                                            wh,
                                            true,
                                            false,
                                        );
                                        sync_overlay_region(&w, &inner_c);
                                        crate::win_native::safe_focus_window(w.window());
                                        w.invoke_focus_root();
                                    }
                                }
                            });
                        });
                    }
                    sync_overlay_region(win, &self.inner);
                    crate::win_native::safe_focus_window(win.window());
                    win.invoke_focus_root();
                }
                return;
            }
        }
        let _ = target_rect;
        sync_overlay_region(win, &self.inner);
    }

    pub fn refit_blocks(&self, win: &OverlayWindow) {
        self.sync_blocks(win);
        sync_overlay_region(win, &self.inner);
    }

    pub fn sync_region(&self, win: &OverlayWindow) {
        sync_overlay_region(win, &self.inner);
    }

    fn sync_blocks(&self, _win: &OverlayWindow) {
        let Ok(mut g) = self.inner.lock() else { return };
        let cw = g.content_w;
        let ch = g.content_h;
        let is_selection = g.is_selection;
        let items: Vec<OverlayBlockItem> = g
            .blocks
            .iter_mut()
            .map(|(b, err, vis, eff_rect)| {
                let (item, eff) = build_block_item(b, err.as_deref(), cw, ch, is_selection);
                *vis = item.visible;
                *eff_rect = eff;
                item
            })
            .collect();
        self.model.set_vec(items);
    }
}

/// Fit `display_text` inside `b`'s initial rect; if it does not fit, try expanding
/// strictly within `b.safe_expand` (obstacle-free uniform background margins) by just
/// the minimum width/height needed for readable layout.
fn fit_or_expand_block(
    b: &OverlayBlockData,
    display_text: &str,
    content_w: f64,
    content_h: f64,
) -> ((f64, f64, f64, f64), f32, bool, bool, bool) {
    let cw = content_w.max(1.0);
    let ch = content_h.max(1.0);
    let mut ex = b.x;
    let mut ey = b.y;
    let mut ew = b.w;
    let mut eh = b.h;

    let w_px = (ew * cw).max(1.0);
    let h_px = (eh * ch).max(1.0);
    let compact = h_px < 22.0 || w_px < 48.0;
    let (font_px, center_v, fits) = fit_block_font(display_text, w_px, h_px, b.lines, compact);
    if fits || display_text.trim().is_empty() || b.w <= 1e-4 || b.h <= 1e-4 {
        return ((ex, ey, ew, eh), font_px, center_v, fits, compact);
    }

    let [sl, st, sr, sb] = b.safe_expand;
    if sl + st + sr + sb <= 1e-5 {
        return ((ex, ey, ew, eh), font_px, center_v, false, compact);
    }

    // 1. If height is below ~16px for a single-line block, borrow minimal safe vertical space.
    let mut eff_h_px = h_px;
    if b.lines <= 1 && eff_h_px < 16.0 && (st + sb) > 1e-5 {
        let need_h = (16.0 - eff_h_px).max(0.0);
        let st_px = st * ch;
        let sb_px = sb * ch;
        let take_t = (need_h * 0.5).min(st_px);
        let take_b = (need_h - take_t).min(sb_px);
        let take_t = (need_h - take_b).min(st_px).max(take_t);
        ey = (ey - take_t / ch).max(0.0);
        eh = (eh + (take_t + take_b) / ch).min(1.0 - ey);
        eff_h_px = (eh * ch).max(1.0);
    }

    // 2. Borrow minimal safe horizontal space so the translation fits at >= 8.5px font.
    let eff_compact = eff_h_px < 22.0 || w_px < 48.0;
    let pad_x = if eff_compact { 4.0 } else { 8.0 };
    let max_line_units = display_text
        .split('\n')
        .map(|para| {
            para.chars()
                .map(|c| if c.is_ascii() { 0.56 } else { 1.02 })
                .sum::<f64>()
        })
        .fold(0.0f64, f64::max);
    let min_needed_w = (max_line_units * 8.5 + pad_x + 1.0).ceil();
    if min_needed_w > w_px && (sl + sr) > 1e-5 {
        let need_w = min_needed_w - w_px;
        let sl_px = sl * cw;
        let sr_px = sr * cw;
        // Prefer expanding right first (natural reading direction for left-aligned labels),
        // then spill into left safe clearance if right alone isn't enough.
        let take_r = need_w.min(sr_px);
        let take_l = (need_w - take_r).min(sl_px);
        ex = (ex - take_l / cw).max(0.0);
        ew = (ew + (take_l + take_r) / cw).min(1.0 - ex);
    }

    let final_w_px = (ew * cw).max(1.0);
    let final_h_px = (eh * ch).max(1.0);
    let final_compact = final_h_px < 22.0 || final_w_px < 48.0;
    let (f2, cv2, fits2) =
        fit_block_font(display_text, final_w_px, final_h_px, b.lines, final_compact);
    if fits2 {
        ((ex, ey, ew, eh), f2, cv2, true, final_compact)
    } else {
        ((b.x, b.y, b.w, b.h), font_px, center_v, false, compact)
    }
}

fn build_block_item(
    b: &OverlayBlockData,
    err: Option<&str>,
    content_w: f64,
    content_h: f64,
    is_selection: bool,
) -> (OverlayBlockItem, (f64, f64, f64, f64)) {
    let suppressed = b.w <= 1e-4 || b.h <= 1e-4;
    let has_error = err.is_some() && b.text.trim().is_empty();
    let display_text = if has_error {
        err.unwrap_or_default().to_string()
    } else {
        b.text.clone()
    };
    let (eff_rect, font_px, center_v, fits, compact) =
        fit_or_expand_block(b, &display_text, content_w, content_h);
    // Selection overlays always display the translation (or error) over the selected text;
    // multi-block OCR overlays preserve original pixels when a block is suppressed, failed,
    // or cannot fit even the minimum readable font size within safe margins.
    let visible = if is_selection {
        !suppressed && !b.loading && !display_text.trim().is_empty()
    } else {
        !suppressed && !has_error && !b.loading && !display_text.trim().is_empty() && fits
    };
    let raw_bg = parse_css_color(
        &b.bg,
        if b.dark {
            Color::from_rgb_u8(36, 36, 38)
        } else {
            Color::from_rgb_u8(255, 255, 255)
        },
    );
    (
        OverlayBlockItem {
            x_pct: eff_rect.0 as f32,
            y_pct: eff_rect.1 as f32,
            w_pct: eff_rect.2 as f32,
            h_pct: eff_rect.3 as f32,
            bg: raw_bg,
            fg: parse_css_color(
                &b.fg,
                if b.dark {
                    Color::from_rgb_u8(250, 246, 238)
                } else {
                    Color::from_rgb_u8(33, 31, 28)
                },
            ),
            text: display_text.into(),
            loading: b.loading,
            has_error,
            font_size: font_px,
            center_v,
            visible,
            compact,
        },
        eff_rect,
    )
}

fn sync_overlay_region(win: &OverlayWindow, inner: &Arc<Mutex<OverlayInner>>) {
    if win.get_space_peeking() {
        crate::win_native::apply_overlay_region(win.window(), &[]);
        return;
    }
    let eye_only = win.get_eye_peeking();
    let sz = win.window().size();
    let sf = (win.window().scale_factor() as f64).max(0.5);
    let win_w = (sz.width as f64) / sf;
    let win_h = (sz.height as f64) / sf;

    let Ok(g) = inner.lock() else { return };
    let mut rects: Vec<(f64, f64, f64, f64, f64)> = Vec::with_capacity(g.blocks.len() + 2);

    let tb_w = 146.0;
    let tb_h = 28.0;
    let tb_x = (win_w.max(g.content_x + g.content_w) - tb_w - 4.0).max(4.0);
    let tb_y = match g.tools_pos {
        1 => (win_h.max(g.content_y + g.content_h + 32.0) - tb_h - 2.0).max(2.0),
        2 => g.content_y + 4.0,
        _ => 2.0,
    };
    rects.push((tb_x, tb_y, tb_w, tb_h, 7.0));

    if !g.status_text.is_empty() {
        let avail_w = (tb_x - 10.0).max(0.0);
        if avail_w >= 56.0 {
            let pref_w = g.status_text.chars().count() as f64 * 11.0 + 24.0;
            let sp_w = pref_w.min(avail_w);
            let sp_x = (tb_x - sp_w - 6.0).max(4.0);
            rects.push((sp_x, tb_y + 1.0, sp_w, 26.0, 7.0));
        }
    }

    if !eye_only {
        for (b, _, visible, eff) in &g.blocks {
            if !*visible || b.loading {
                continue;
            }
            let bx = g.content_x + eff.0 * g.content_w;
            let by = g.content_y + eff.1 * g.content_h;
            let bw = eff.2 * g.content_w;
            let bh = eff.3 * g.content_h;
            let rad = if bh < 22.0 || bw < 48.0 { 2.0 } else { 4.0 };
            rects.push((bx, by, bw, bh, rad));
        }
    }

    crate::win_native::apply_overlay_region(win.window(), &rects);
}

/// Binary-search font size in 0.5px steps (8.5..=hi).
/// Returns `(font_size, center_v, fits)` where `fits == false` signals that even the
/// minimum readable font size overflows the box so the original pixels should be preserved.
fn fit_block_font(
    text: &str,
    w_px: f64,
    h_px: f64,
    lines_hint: usize,
    compact: bool,
) -> (f32, bool, bool) {
    let lines = lines_hint.max(1) as f64;
    let line_h = h_px / lines;
    let hi = ((line_h * 0.72 * 2.0).round() / 2.0).clamp(11.0, 36.0);
    let center_v = lines_hint <= 1 && h_px < 54.0;
    if text.trim().is_empty() {
        return (hi as f32, center_v, false);
    }

    let pad_x = if compact { 4.0 } else { 8.0 };
    let pad_y = if compact { 0.0 } else { 2.0 };
    let avail_w = w_px - pad_x;
    let avail_h = h_px - pad_y;
    if avail_w < 8.0 || avail_h < 10.0 {
        return (8.5, center_v, false);
    }

    let line_height_factor = if compact && lines_hint <= 1 { 1.18 } else { 1.32 };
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
        (total_lines as f64) * fs * line_height_factor <= avail_h
    };

    if fits(hi) {
        return (hi as f32, center_v, true);
    }
    let min_fs = 8.5;
    if !fits(min_fs) {
        return (min_fs as f32, center_v, false);
    }
    let mut lo = min_fs;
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
    (best as f32, center_v, true)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_block_font_rejects_unreadable_tiny_box() {
        // 8px text box padded by 1px top/bottom -> 10px total height < 8.5 * 1.18 = 10.03
        let (_, _, fits_tiny_h) = fit_block_font("电源", 40.0, 10.0, 1, true);
        assert!(!fits_tiny_h);

        // 12px Evaluation Board borrowed to 20px physical -> 13.33 logical px at 150% DPI
        let (_, _, fits_eval_150) = fit_block_font("评估板", 58.0, 13.33, 1, true);
        assert!(fits_eval_150);

        // 24x14 compact box with two CJK chars (avail_w=20, avail_h=14, 8.5*2.04=17.34 <= 20)
        let (_, _, fits_ok) = fit_block_font("电源", 24.0, 14.0, 1, true);
        assert!(fits_ok);

        // Normal paragraph box fits comfortably
        let (_, _, fits_para) = fit_block_font("启用后，ADC 自由运行。", 260.0, 48.0, 2, false);
        assert!(fits_para);
    }

    #[test]
    fn fit_or_expand_block_uses_safe_margins_only_when_needed() {
        let mk = |w_px: f64, h_px: f64, safe_r_px: f64| OverlayBlockData {
            idx: 0,
            x: 100.0 / 740.0,
            y: 40.0 / 190.0,
            w: w_px / 740.0,
            h: h_px / 190.0,
            safe_expand: [0.0, 0.0, safe_r_px / 740.0, 0.0],
            lines: 1,
            bg: "#ffffff".into(),
            fg: "#211f1c".into(),
            dark: false,
            text: "文件".into(),
            loading: false,
        };

        // 19x17 File with 0 safe margin cannot fit "文件" -> stays hidden
        let blocked = mk(19.0, 17.0, 0.0);
        let (_, _, _, fits_blocked, _) = fit_or_expand_block(&blocked, "文件", 740.0, 190.0);
        assert!(!fits_blocked);

        // 19x17 File with 30px obstacle-free right margin expands cleanly to fit "文件" and "系统设置"
        let clear = mk(19.0, 17.0, 30.0);
        let (eff2, _, _, fits2, _) = fit_or_expand_block(&clear, "文件", 740.0, 190.0);
        assert!(fits2);
        assert!(eff2.2 * 740.0 >= 22.0 && eff2.2 * 740.0 <= 25.0);

        let (eff4, _, _, fits4, _) = fit_or_expand_block(&clear, "系统设置", 740.0, 190.0);
        assert!(fits4);
        assert!(eff4.2 * 740.0 >= 39.0 && eff4.2 * 740.0 <= 49.0);
    }

    #[test]
    fn selection_overlay_always_renders_tight_or_error_blocks() {
        let tight = OverlayBlockData {
            idx: 0,
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            safe_expand: [0.0; 4],
            lines: 1,
            bg: "#ffffff".into(),
            fg: "#211f1c".into(),
            dark: false,
            text: "这是一段比选框更长的中文译文".into(),
            loading: false,
        };
        let (ocr_item, _) = build_block_item(&tight, None, 60.0, 20.0, false);
        assert!(!ocr_item.visible, "OCR overlay preserves original pixels on tight overflow");

        let (sel_item, _) = build_block_item(&tight, None, 60.0, 20.0, true);
        assert!(sel_item.visible, "selection overlay must always show translation");

        let mut err_blk = tight.clone();
        err_blk.text.clear();
        let (sel_err, _) = build_block_item(&err_blk, Some("网络超时"), 60.0, 20.0, true);
        assert!(sel_err.visible);
        assert!(sel_err.has_error);
    }
}
