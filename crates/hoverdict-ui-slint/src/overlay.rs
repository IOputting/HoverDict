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
type QuantizedRegionRect = (i32, i32, i32, i32, i32);
type RegionCacheKey = (i32, Vec<QuantizedRegionRect>);

struct OverlayBlockState {
    data: OverlayBlockData,
    error: Option<String>,
    visible_fit: bool,
    preserved_original: bool,
    revealed: bool,
    eff_rect: NormRect,
    pop_rect: (f64, f64, f64, f64),
}

struct OverlayInner {
    seq: u64,
    original: String,
    status_text: String,
    selection_notice: String,
    content_x: f64,
    content_y: f64,
    content_w: f64,
    content_h: f64,
    tools_pos: i32,
    is_selection: bool,
    truncated_blocks: usize,
    pinned: bool,
    #[cfg(target_os = "macos")]
    macos_peeking: bool,
    blocks: Vec<OverlayBlockState>,
    last_region_key: Option<RegionCacheKey>,
    region_retries: u8,
    region_sync_scheduled: bool,
}

impl Default for OverlayInner {
    fn default() -> Self {
        Self {
            seq: 0,
            original: String::new(),
            status_text: String::new(),
            selection_notice: String::new(),
            content_x: 0.0,
            content_y: 0.0,
            content_w: 320.0,
            content_h: 120.0,
            tools_pos: 0,
            is_selection: false,
            truncated_blocks: 0,
            pinned: false,
            #[cfg(target_os = "macos")]
            macos_peeking: false,
            blocks: Vec::new(),
            last_region_key: None,
            region_retries: 0,
            region_sync_scheduled: false,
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
        #[cfg(target_os = "macos")]
        {
            win.set_external_space_peek(true);
            win.set_mac_markers(true);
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
                            .filter(|e| {
                                !e.data.is_qr
                                    && e.error.is_none()
                                    && e.data.w > 1e-4
                                    && e.data.h > 1e-4
                            })
                            .map(|e| e.data.text.trim())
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
                                .filter(|e| {
                                    !e.data.is_qr
                                        && e.error.is_none()
                                        && e.data.w > 1e-4
                                        && e.data.h > 1e-4
                                })
                                .map(|e| e.data.text.trim())
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("\n")
                        }
                    })
                    .unwrap_or_default();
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
                controller::hide_window(&ctx_c, WindowId::Overlay);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_peek_changed(move || {
                if let Some(w) = weak.upgrade() {
                    sync_overlay_region(&w, &inner_c);
                }
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_refresh_region_clicked(move || {
                controller::refresh_last_ocr_region(&ctx_c);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let model_c = model.clone();
            let weak = win.as_weak();
            win.on_toggle_preserved_block(move |block_idx| {
                let Some(w) = weak.upgrade() else { return };
                let (win_w, win_h) = window_logical_size(&w);
                let update = {
                    let Ok(mut g) = inner_c.lock() else { return };
                    let ctx_geom = OverlayGeom::from_inner(&g, win_w, win_h);
                    let row = g
                        .blocks
                        .iter_mut()
                        .enumerate()
                        .find(|(_, e)| e.data.idx as i32 == block_idx && e.preserved_original)
                        .map(|(row_idx, entry)| {
                            entry.revealed = !entry.revealed;
                            let built = build_block_item(
                                &entry.data,
                                entry.error.as_deref(),
                                entry.revealed,
                                ctx_geom,
                            );
                            entry.visible_fit = built.item.visible;
                            entry.preserved_original = built.item.preserved_original;
                            entry.eff_rect = built.eff_rect;
                            entry.pop_rect = built.pop_rect;
                            (row_idx, built.item)
                        });
                    row.map(|(row_idx, item)| {
                        let any_rev = g.blocks.iter().any(|e| e.preserved_original && e.revealed);
                        controller::set_overlay_has_popover(&ctx_c, any_rev);
                        let (status, has_pres, all_rev) = compute_overlay_status(&g);
                        g.status_text = status.clone();
                        (row_idx, item, status, has_pres, all_rev)
                    })
                };
                if let Some((row_idx, item, status, has_pres, all_rev)) = update {
                    if row_idx < model_c.row_count() {
                        model_c.set_row_data(row_idx, item);
                    }
                    w.set_status_text(status.into());
                    w.set_has_preserved_original(has_pres);
                    w.set_all_preserved_revealed(all_rev);
                    sync_overlay_region(&w, &inner_c);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let model_c = model.clone();
            let weak = win.as_weak();
            win.on_toggle_all_preserved(move || {
                let Some(w) = weak.upgrade() else { return };
                let (win_w, win_h) = window_logical_size(&w);
                let (items, status, has_pres, all_rev) = {
                    let Ok(mut g) = inner_c.lock() else { return };
                    let any_hidden = g
                        .blocks
                        .iter()
                        .any(|e| e.preserved_original && !e.revealed);
                    let target_reveal = any_hidden;
                    let ctx_geom = OverlayGeom::from_inner(&g, win_w, win_h);
                    let mut out = Vec::with_capacity(g.blocks.len());
                    let mut placed_pops: Vec<(f64, f64, f64, f64)> = Vec::new();
                    for entry in &mut g.blocks {
                        if entry.preserved_original {
                            entry.revealed = target_reveal;
                        }
                        let mut built = build_block_item(
                            &entry.data,
                            entry.error.as_deref(),
                            entry.revealed,
                            ctx_geom,
                        );
                        if entry.preserved_original && entry.revealed {
                            avoid_popout_overlap(&mut built, &placed_pops, ctx_geom);
                            placed_pops.push(built.pop_rect);
                        }
                        entry.visible_fit = built.item.visible;
                        entry.preserved_original = built.item.preserved_original;
                        entry.eff_rect = built.eff_rect;
                        entry.pop_rect = built.pop_rect;
                        out.push(built.item);
                    }
                    let any_rev = g.blocks.iter().any(|e| e.preserved_original && e.revealed);
                    controller::set_overlay_has_popover(&ctx_c, any_rev);
                    let (status, has_pres, all_rev) = compute_overlay_status(&g);
                    g.status_text = status.clone();
                    (out, status, has_pres, all_rev)
                };
                model_c.set_vec(items);
                w.set_status_text(status.into());
                w.set_has_preserved_original(has_pres);
                w.set_all_preserved_revealed(all_rev);
                sync_overlay_region(&w, &inner_c);
            });
        }

        {
            let ctx_c = Arc::clone(&ctx);
            win.on_open_qr_link(move |url| {
                controller::open_qr_url(url.to_string());
                controller::hide_window(&ctx_c, WindowId::Overlay);
            });
        }
        {
            let weak = win.as_weak();
            win.on_copy_qr_text(move |text| {
                let s = text.to_string();
                if !s.trim().is_empty() {
                    controller::copy_text(s);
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

        Self { inner, model }
    }

    pub fn apply_state(&self, win: &OverlayWindow, payload: OverlayStatePayload) {
        let tools_pos = match payload.tools_pos {
            "bottom" => 1,
            "inside" => 2,
            _ => 0,
        };
        let selection_notice = if payload.is_selection {
            payload.status_text.clone()
        } else {
            String::new()
        };
        let translatable_total = payload.blocks.iter().filter(|b| !b.is_qr).count();
        let status_text = if !payload.status_text.is_empty() {
            if payload.is_selection && payload.blocks.iter().any(|b| b.loading) {
                format!("正在翻译… · {}", payload.status_text)
            } else {
                payload.status_text
            }
        } else if translatable_total > 0 && payload.blocks.iter().any(|b| !b.is_qr && b.loading) {
            if payload.is_selection {
                "正在翻译…".into()
            } else {
                format!("正在翻译 0/{translatable_total}")
            }
        } else {
            String::new()
        };
        {
            let Ok(mut g) = self.inner.lock() else { return };
            let same_page = g.seq == payload.seq && g.seq != 0;
            g.seq = payload.seq;
            g.original = payload.original;
            g.status_text = status_text.clone();
            g.selection_notice = selection_notice;
            g.content_x = payload.content_x;
            g.content_y = payload.content_y;
            g.content_w = payload.content_w.max(1.0);
            g.content_h = payload.content_h.max(1.0);
            g.tools_pos = tools_pos;
            g.is_selection = payload.is_selection;
            g.truncated_blocks = payload.truncated_blocks;
            g.pinned = payload.pinned;
            #[cfg(target_os = "macos")]
            if !same_page {
                g.macos_peeking = false;
            }
            #[cfg(not(target_os = "macos"))]
            let _ = same_page;
            g.last_region_key = None;
            g.region_retries = 0;
            g.region_sync_scheduled = false;
            g.blocks = payload
                .blocks
                .into_iter()
                .map(|b| {
                    let r = (b.x, b.y, b.w, b.h);
                    OverlayBlockState {
                        data: b,
                        error: None,
                        visible_fit: false,
                        preserved_original: false,
                        revealed: false,
                        eff_rect: r,
                        pop_rect: (0.0, 0.0, 0.0, 0.0),
                    }
                })
                .collect();
        }
        win.global::<crate::Theme>().set_dark(payload.dark);
        win.set_space_peeking(false);
        win.set_eye_peeking(false);
        win.set_pinned(payload.pinned);
        win.set_has_preserved_original(false);
        win.set_all_preserved_revealed(false);
        win.set_is_selection(payload.is_selection);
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
        self.apply_block_updates(win, vec![upd]);
    }

    pub fn apply_block_updates(&self, win: &OverlayWindow, updates: Vec<OverlayBlockUpdate>) {
        if updates.is_empty() {
            return;
        }
        let (win_w, win_h) = window_logical_size(win);
        let applied: Option<(Vec<(usize, OverlayBlockItem)>, String, bool, bool, bool)> = {
            let Ok(mut g) = self.inner.lock() else { return };
            let ctx_geom = OverlayGeom::from_inner(&g, win_w, win_h);
            let mut changed = Vec::with_capacity(updates.len());
            for upd in updates {
                if g.seq != upd.seq {
                    continue;
                }
                let row_idx_opt = if g.blocks.get(upd.idx).is_some_and(|e| e.data.idx == upd.idx) {
                    Some(upd.idx)
                } else {
                    g.blocks.iter().position(|e| e.data.idx == upd.idx)
                };
                if let Some(row_idx) = row_idx_opt {
                    let entry = &mut g.blocks[row_idx];
                    entry.data.loading = false;
                    entry.data.text = upd.text;
                    entry.error = upd.error;
                    let built = build_block_item(
                        &entry.data,
                        entry.error.as_deref(),
                        entry.revealed,
                        ctx_geom,
                    );
                    entry.visible_fit = built.item.visible;
                    entry.preserved_original = built.item.preserved_original;
                    entry.eff_rect = built.eff_rect;
                    entry.pop_rect = built.pop_rect;
                    changed.push((row_idx, built.item));
                }
            }
            if changed.is_empty() {
                None
            } else {
                let total = g.blocks.iter().filter(|e| !e.data.is_qr).count();
                let done = g
                    .blocks
                    .iter()
                    .filter(|e| !e.data.is_qr && !e.data.loading)
                    .count();
                let hidden = g
                    .blocks
                    .iter()
                    .filter(|e| !e.data.is_qr && !e.data.loading && !e.visible_fit)
                    .count();
                if done == total && hidden > 0 {
                    let mut hidden_err = 0usize;
                    let mut hidden_suppressed = 0usize;
                    let mut hidden_fit = 0usize;
                    for e in &g.blocks {
                        if e.data.is_qr || e.visible_fit {
                            continue;
                        }
                        if e.data.w <= 1e-4 || e.data.h <= 1e-4 {
                            hidden_suppressed += 1;
                        } else if e.error.is_some() || e.data.text.trim().is_empty() {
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
                let (next_status, has_pres, all_rev) = compute_overlay_status(&g);
                g.status_text = next_status.clone();
                let sync_now = done <= changed.len() || done == total;
                Some((changed, next_status, has_pres, all_rev, sync_now))
            }
        };
        if let Some((changed, next_status, has_pres, all_rev, sync_now)) = applied {
            let row_count = self.model.row_count();
            for (row_idx, item) in changed {
                if row_idx < row_count {
                    self.model.set_row_data(row_idx, item);
                }
            }
            win.set_status_text(next_status.into());
            win.set_has_preserved_original(has_pres);
            win.set_all_preserved_revealed(all_rev);
            if sync_now {
                sync_overlay_region(win, &self.inner);
            } else {
                schedule_overlay_region_sync(win, &self.inner);
            }
        }
    }

    pub fn invalidate_region_cache(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.last_region_key = None;
            g.region_retries = 0;
        }
    }

    pub fn has_revealed_popover(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.blocks.iter().any(|e| e.preserved_original && e.revealed))
            .unwrap_or(false)
    }

    #[cfg(target_os = "macos")]
    pub fn is_macos_peeking(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.macos_peeking)
            .unwrap_or(false)
    }

    pub fn set_peeking(
        &self,
        win: &OverlayWindow,
        peeking: bool,
        target_rect: Option<(i32, i32, i32, i32)>,
    ) {
        #[cfg(target_os = "macos")]
        {
            // On macOS, hiding blocks in Slint causes softbuffer to paint 0x00000000
            // (solid black) inside the CAShapeLayer mask. Toggle NSWindow alphaValue
            // directly for instant, zero-flash WindowServer peek, idempotently across
            // both local winit focus Space events and global key events.
            let _ = target_rect;
            let changed = self
                .inner
                .lock()
                .map(|mut g| {
                    if g.macos_peeking == peeking {
                        false
                    } else {
                        g.macos_peeking = peeking;
                        true
                    }
                })
                .unwrap_or(true);
            if changed {
                crate::win_native::set_macos_window_alpha(
                    win.window(),
                    if peeking { 0.0 } else { 1.0 },
                );
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            win.set_space_peeking(peeking);
            #[cfg(target_os = "linux")]
            {
                if win.get_external_space_peek() {
                    use slint::winit_030::WinitWindowAccessor;
                    let _ = win.window().with_winit_window(|w| {
                        w.set_visible(!peeking);
                    });
                    if !peeking {
                        self.invalidate_region_cache();
                        let peek_seq = self.inner.lock().map(|g| g.seq).unwrap_or(0);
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
                                    let same_seq = inner_c
                                        .lock()
                                        .map(|g| g.seq == peek_seq)
                                        .unwrap_or(false);
                                    if !same_seq {
                                        return;
                                    }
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
                                            crate::win_native::force_activate_overlay(w.window());
                                            w.invoke_focus_root();
                                        }
                                    }
                                });
                            });
                        }
                        sync_overlay_region(win, &self.inner);
                        crate::win_native::force_activate_overlay(win.window());
                        win.invoke_focus_root();
                    }
                    return;
                }
            }
            let _ = target_rect;
            sync_overlay_region(win, &self.inner);
        }
    }

    pub fn refit_blocks(&self, win: &OverlayWindow) {
        self.sync_blocks(win);
        sync_overlay_region(win, &self.inner);
    }

    pub fn sync_region(&self, win: &OverlayWindow) {
        sync_overlay_region(win, &self.inner);
    }

    fn sync_blocks(&self, win: &OverlayWindow) {
        let (win_w, win_h) = window_logical_size(win);
        let (items, status, has_pres, all_rev) = {
            let Ok(mut g) = self.inner.lock() else { return };
            let ctx_geom = OverlayGeom::from_inner(&g, win_w, win_h);
            let mut placed_pops: Vec<(f64, f64, f64, f64)> = Vec::new();
            let items: Vec<OverlayBlockItem> = g
                .blocks
                .iter_mut()
                .map(|entry| {
                    let mut built = build_block_item(
                        &entry.data,
                        entry.error.as_deref(),
                        entry.revealed,
                        ctx_geom,
                    );
                    if entry.preserved_original && entry.revealed {
                        avoid_popout_overlap(&mut built, &placed_pops, ctx_geom);
                        placed_pops.push(built.pop_rect);
                    }
                    entry.visible_fit = built.item.visible;
                    entry.preserved_original = built.item.preserved_original;
                    entry.eff_rect = built.eff_rect;
                    entry.pop_rect = built.pop_rect;
                    built.item
                })
                .collect();
            let (status, has_pres, all_rev) = if g.blocks.is_empty() {
                (g.status_text.clone(), false, false)
            } else {
                compute_overlay_status(&g)
            };
            g.status_text = status.clone();
            (items, status, has_pres, all_rev)
        };
        self.model.set_vec(items);
        win.set_status_text(status.into());
        win.set_has_preserved_original(has_pres);
        win.set_all_preserved_revealed(all_rev);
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
    let line_h_px = if b.line_h_norm > 0.0 {
        b.line_h_norm * ch
    } else {
        0.0
    };
    let (font_px, center_v, fits) =
        fit_block_font(display_text, w_px, h_px, b.lines, compact, line_h_px);
    if !fits && !compact && b.lines > 1 {
        let (small, center, ok) =
            fit_block_font(display_text, w_px, h_px, b.lines, true, line_h_px);
        if ok {
            return ((ex, ey, ew, eh), small, center, true, true);
        }
    }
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
                .map(glyph_units)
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
    let (f2, cv2, fits2) = fit_block_font(
        display_text,
        final_w_px,
        final_h_px,
        b.lines,
        final_compact,
        line_h_px,
    );
    if fits2 {
        return ((ex, ey, ew, eh), f2, cv2, true, final_compact);
    }

    // Long translations can wrap even when a formula blocks horizontal growth.
    // Use only the verified vertical clearance, preferring a centred second line.
    let room = (st + sb) * ch;
    if room > 0.5 {
        let width = final_w_px;
        let max_h = (h_px + room).min(h_px + 48.0);
        let mut height = h_px;
        while height < max_h {
            height = (height + 2.0).min(max_h);
            let tight = height < 22.0 || width < 48.0;
            let (font, center, fits) = fit_block_font(
                display_text, width, height, b.lines, tight, line_h_px,
            );
            if !fits {
                continue;
            }
            // Leave room for word boundaries and the renderer's line metrics.
            let height = (height + 5.0).min(max_h);
            let extra = height - h_px;
            let top = (extra * 0.5).max(extra - sb * ch).min(st * ch);
            let y = (b.y - top / ch).max(0.0);
            return (
                (ex, y, ew, (height / ch).min(1.0 - y)),
                font, center, true, tight,
            );
        }
    }
    ((b.x, b.y, b.w, b.h), font_px, center_v, false, compact)
}

#[derive(Clone, Copy)]
struct OverlayGeom {
    content_x: f64,
    content_y: f64,
    content_w: f64,
    content_h: f64,
    win_w: f64,
    win_h: f64,
    tools_pos: i32,
    is_selection: bool,
}

struct BuiltBlockItem {
    item: OverlayBlockItem,
    eff_rect: NormRect,
    pop_rect: (f64, f64, f64, f64),
}

fn window_logical_size(win: &OverlayWindow) -> (f64, f64) {
    let sz = win.window().size();
    let sf = (win.window().scale_factor() as f64).max(0.5);
    ((sz.width as f64) / sf, (sz.height as f64) / sf)
}

fn compute_overlay_status(g: &OverlayInner) -> (String, bool, bool) {
    let total = g.blocks.iter().filter(|e| !e.data.is_qr).count();
    let done = g
        .blocks
        .iter()
        .filter(|e| !e.data.is_qr && !e.data.loading)
        .count();
    if done < total {
        let msg = if g.is_selection {
            if g.selection_notice.is_empty() {
                "正在翻译…".into()
            } else {
                format!("正在翻译… · {}", g.selection_notice)
            }
        } else {
            format!("正在翻译 {done}/{total}")
        };
        return (msg, false, false);
    }
    if g.is_selection {
        return (g.selection_notice.clone(), false, false);
    }
    let preserved_total = g
        .blocks
        .iter()
        .filter(|e| !e.data.is_qr && e.preserved_original)
        .count();
    let preserved_hidden = g
        .blocks
        .iter()
        .filter(|e| !e.data.is_qr && e.preserved_original && !e.revealed)
        .count();
    // Ignore overlap-suppressed 0x0 duplicate boxes and QR cards; only count real translation failures.
    let failed_count = g
        .blocks
        .iter()
        .filter(|e| {
            !e.data.is_qr
                && !e.data.loading
                && !e.visible_fit
                && !e.preserved_original
                && e.data.w > 1e-4
                && e.data.h > 1e-4
                && (e.error.is_some() || e.data.text.trim().is_empty())
        })
        .count();
    let trunc_suffix = if g.truncated_blocks > 0 {
        format!(" · 另有 {} 块未处理", g.truncated_blocks)
    } else {
        String::new()
    };
    if preserved_total > 0 {
        if preserved_hidden == 0 {
            let msg = if failed_count > 0 {
                format!("已展开 {preserved_total} 处 · {failed_count} 处翻译失败{trunc_suffix} · 点此收起")
            } else {
                format!("已展开 {preserved_total} 处原图译文{trunc_suffix} · 点此收起")
            };
            return (msg, true, true);
        }
        let msg = if failed_count > 0 {
            format!("另有 {preserved_hidden} 处保留原图（{failed_count} 处失败）{trunc_suffix} · 点此展开")
        } else {
            format!("另有 {preserved_hidden} 处保留原图{trunc_suffix} · 点此展开")
        };
        return (msg, true, false);
    }
    if failed_count > 0 {
        return (format!("{failed_count} 处翻译失败{trunc_suffix}"), false, false);
    }
    if g.truncated_blocks > 0 {
        return (
            format!("仅处理前 {total} 块 · 另有 {} 块未处理，可缩小选区", g.truncated_blocks),
            false,
            false,
        );
    }
    (String::new(), false, false)
}

/// Compute a readable floating card rectangle (in overlay window logical coordinates)
/// anchored near a preserved-original block, clamped cleanly inside the window bounds
/// and clear of the floating toolbar strip.
fn compute_preserved_popup_rect(
    b: &OverlayBlockData,
    display_text: &str,
    geom: OverlayGeom,
) -> ((f64, f64, f64, f64), f32) {
    let pop_fs = if geom.win_h < 120.0 { 11.0 } else { 12.0 };
    let pad_x = 28.0; // 7px left + 21px right (for collapse button)
    let pad_y = 10.0;
    let max_card_w = (geom.win_w - 8.0).clamp(64.0, 360.0);
    let max_line_units = display_text
        .split('\n')
        .map(|para| para.chars().map(glyph_units).sum::<f64>())
        .fold(0.0f64, f64::max);
    let ideal_w = (max_line_units * pop_fs + pad_x + 4.0).ceil();
    let orig_w = (b.w * geom.content_w).max(16.0);
    let pop_w = ideal_w.max(orig_w.min(max_card_w)).clamp(44.0, max_card_w);

    let avail_w = (pop_w - pad_x).max(20.0);
    let capacity = (avail_w / pop_fs).max(1.0);
    let total_lines: usize = display_text
        .split('\n')
        .map(|para| wrapped_lines(para, capacity))
        .sum();
    let top_min = if geom.tools_pos == 0 { 32.0 } else { 4.0 };
    let bot_max = if geom.tools_pos == 1 {
        (geom.win_h - 32.0).max(top_min + 26.0)
    } else {
        (geom.win_h - 4.0).max(top_min + 26.0)
    };
    let max_card_h = (bot_max - top_min).max(26.0);
    let pop_h = ((total_lines as f64) * pop_fs * 1.38 + pad_y)
        .ceil()
        .clamp(24.0, max_card_h);

    let orig_cx = geom.content_x + (b.x + b.w * 0.5) * geom.content_w;
    let orig_cy = geom.content_y + (b.y + b.h * 0.5) * geom.content_h;
    let pop_x = (orig_cx - pop_w * 0.5).clamp(4.0, (geom.win_w - pop_w - 4.0).max(4.0));
    let pop_y = (orig_cy - pop_h * 0.5).clamp(top_min, (bot_max - pop_h).max(top_min));
    ((pop_x, pop_y, pop_w, pop_h), pop_fs as f32)
}

impl OverlayGeom {
    fn from_inner(g: &OverlayInner, win_w: f64, win_h: f64) -> Self {
        let bottom_toolbar = if g.tools_pos == 1 { 32.0 } else { 0.0 };
        Self {
            content_x: g.content_x,
            content_y: g.content_y,
            content_w: g.content_w,
            content_h: g.content_h,
            win_w: win_w.max(g.content_x + g.content_w),
            win_h: win_h.max(g.content_y + g.content_h + bottom_toolbar),
            tools_pos: g.tools_pos,
            is_selection: g.is_selection,
        }
    }
}

/// Shift a revealed popout card vertically when it overlaps an earlier revealed card,
/// staying cleanly clamped inside the window's usable content band.
fn avoid_popout_overlap(
    built: &mut BuiltBlockItem,
    placed: &[(f64, f64, f64, f64)],
    geom: OverlayGeom,
) {
    let (px, mut py, pw, ph) = built.pop_rect;
    let top_min = if geom.tools_pos == 0 { 32.0 } else { 4.0 };
    let bot_max = if geom.tools_pos == 1 {
        (geom.win_h - 32.0).max(top_min + 26.0)
    } else {
        (geom.win_h - 4.0).max(top_min + 26.0)
    };
    let overlaps = |y: f64| -> Option<(f64, f64)> {
        for &(ox, oy, ow, oh) in placed {
            let x_ov = px < ox + ow - 2.0 && px + pw > ox + 2.0;
            let y_ov = y < oy + oh - 2.0 && y + ph > oy + 2.0;
            if x_ov && y_ov {
                return Some((oy, oh));
            }
        }
        None
    };
    for _ in 0..8 {
        let Some((oy, oh)) = overlaps(py) else {
            break;
        };
        let below = oy + oh + 4.0;
        let above = oy - ph - 4.0;
        if below + ph <= bot_max {
            py = below;
        } else if above >= top_min {
            py = above;
        } else {
            py = below.min((bot_max - ph).max(top_min));
            break;
        }
    }
    py = py.clamp(top_min, (bot_max - ph).max(top_min));
    built.pop_rect = (px, py, pw, ph);
    built.item.pop_y = py as f32;
}

fn format_qr_card_label(content: &str, url: Option<&str>) -> String {
    let raw = url.unwrap_or(content).trim();
    let stripped = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw)
        .trim_end_matches('/');
    if stripped.is_empty() {
        raw.to_string()
    } else {
        stripped.to_string()
    }
}

fn build_block_item(
    b: &OverlayBlockData,
    err: Option<&str>,
    revealed: bool,
    geom: OverlayGeom,
) -> BuiltBlockItem {
    if b.is_qr {
        let eff_rect = (b.x, b.y, b.w, b.h);
        let box_h_px = (b.h * geom.content_h).max(16.0);
        let font_px = (box_h_px * 0.16).clamp(11.0, 14.0) as f32;
        let display_label = format_qr_card_label(&b.text, b.link_url.as_deref());
        let visible = b.w > 1e-4 && b.h > 1e-4 && !b.text.trim().is_empty();
        return BuiltBlockItem {
            item: OverlayBlockItem {
                idx: b.idx as i32,
                x_pct: eff_rect.0 as f32,
                y_pct: eff_rect.1 as f32,
                w_pct: eff_rect.2 as f32,
                h_pct: eff_rect.3 as f32,
                bg: Color::from_rgb_u8(255, 255, 255),
                fg: Color::from_rgb_u8(33, 31, 28),
                has_backdrop: false,
                backdrop: slint::Image::default(),
                text: b.text.clone().into(),
                loading: false,
                has_error: false,
                font_size: font_px,
                bold: false,
                center_v: true,
                visible,
                compact: false,
                preserved_original: false,
                revealed: false,
                pop_x: 0.0,
                pop_y: 0.0,
                pop_w: 0.0,
                pop_h: 0.0,
                pop_font_size: 12.0,
                is_qr: true,
                link_url: b.link_url.clone().unwrap_or_default().into(),
                display_label: display_label.into(),
            },
            eff_rect,
            pop_rect: (0.0, 0.0, 0.0, 0.0),
        };
    }

    let suppressed = b.w <= 1e-4 || b.h <= 1e-4;
    let has_error = err.is_some();
    let display_text = if has_error {
        err.unwrap_or_default().to_string()
    } else {
        b.text.clone()
    };
    let (eff_rect, font_px, center_v, fits, compact) =
        fit_or_expand_block(b, &display_text, geom.content_w, geom.content_h);
    // Selection overlays always display the translation (or error) over the selected text;
    // multi-block OCR overlays preserve original pixels when a block is suppressed, failed,
    // or cannot fit even the minimum readable font size within safe margins.
    let visible = if geom.is_selection {
        !suppressed && !b.loading && !display_text.trim().is_empty()
    } else {
        !suppressed && !has_error && !b.loading && !display_text.trim().is_empty() && fits
    };
    let preserved_original = !geom.is_selection
        && !suppressed
        && !has_error
        && !b.loading
        && !display_text.trim().is_empty()
        && !fits;
    let (pop_rect, pop_font_size) = if preserved_original {
        compute_preserved_popup_rect(b, &display_text, geom)
    } else {
        ((0.0, 0.0, 0.0, 0.0), 12.0)
    };
    let raw_bg = parse_css_color(
        &b.bg,
        if b.dark {
            Color::from_rgb_u8(36, 36, 38)
        } else {
            Color::from_rgb_u8(255, 255, 255)
        },
    );
    let (has_backdrop, backdrop) = match &b.backdrop {
        Some(bd)
            if bd.width > 0
                && bd.height > 0
                && bd.rgb.len() == (bd.width as usize) * (bd.height as usize) * 3 =>
        {
            let buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::clone_from_slice(
                &bd.rgb,
                bd.width,
                bd.height,
            );
            (true, slint::Image::from_rgb8(buf))
        }
        _ => (false, slint::Image::default()),
    };
    BuiltBlockItem {
        item: OverlayBlockItem {
            idx: b.idx as i32,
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
            has_backdrop,
            backdrop,
            text: display_text.into(),
            loading: b.loading,
            has_error,
            font_size: font_px,
            bold: b.bold,
            center_v,
            visible,
            compact,
            preserved_original,
            revealed: preserved_original && revealed,
            pop_x: pop_rect.0 as f32,
            pop_y: pop_rect.1 as f32,
            pop_w: pop_rect.2 as f32,
            pop_h: pop_rect.3 as f32,
            pop_font_size,
            is_qr: false,
            link_url: slint::SharedString::default(),
            display_label: slint::SharedString::default(),
        },
        eff_rect,
        pop_rect,
    }
}

fn schedule_overlay_region_sync(win: &OverlayWindow, inner: &Arc<Mutex<OverlayInner>>) {
    let should_schedule = {
        let Ok(mut g) = inner.lock() else { return };
        if g.region_sync_scheduled {
            false
        } else {
            g.region_sync_scheduled = true;
            true
        }
    };
    if !should_schedule {
        return;
    }
    let weak = win.as_weak();
    let inner_c = Arc::clone(inner);
    slint::Timer::single_shot(Duration::from_millis(16), move || {
        if let Some(w) = weak.upgrade() {
            sync_overlay_region(&w, &inner_c);
        } else if let Ok(mut g) = inner_c.lock() {
            g.region_sync_scheduled = false;
        }
    });
}

fn sync_overlay_region(win: &OverlayWindow, inner: &Arc<Mutex<OverlayInner>>) {
    if win.get_space_peeking() {
        if let Ok(mut g) = inner.lock() {
            g.last_region_key = None;
            g.region_sync_scheduled = false;
        }
        submit_region(win, inner, &[], None);
        return;
    }
    let eye_only = win.get_eye_peeking();
    let (win_w, win_h) = window_logical_size(win);
    let scale_pct = (win.window().scale_factor().max(0.5) * 100.0).round() as i32;

    let (rects, cache_key) = {
        let Ok(mut g) = inner.lock() else { return };
        g.region_sync_scheduled = false;
        let mut rects: Vec<(f64, f64, f64, f64, f64)> = Vec::with_capacity(g.blocks.len() + 2);

        let tb_w = if g.is_selection { 146.0 } else { 172.0 };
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
                let units: f64 = g.status_text.chars().map(glyph_units).sum();
                let pref_w = units * 11.0 + 22.0;
                let sp_w = pref_w.min(avail_w);
                let sp_x = (tb_x - sp_w - 6.0).max(4.0);
                rects.push((sp_x, tb_y + 1.0, sp_w, 26.0, 7.0));
            }
        }

        if !eye_only {
            for entry in &g.blocks {
                if entry.data.loading {
                    continue;
                }
                if entry.visible_fit {
                    let bx = g.content_x + entry.eff_rect.0 * g.content_w;
                    let by = g.content_y + entry.eff_rect.1 * g.content_h;
                    let bw = entry.eff_rect.2 * g.content_w;
                    let bh = entry.eff_rect.3 * g.content_h;
                    let rad = if bh < 22.0 || bw < 48.0 { 2.0 } else { 4.0 };
                    rects.push((bx, by, bw, bh, rad));
                } else if entry.preserved_original {
                    if entry.revealed {
                        let (px, py, pw, ph) = entry.pop_rect;
                        rects.push((px, py, pw, ph, 6.0));
                    } else {
                        let bx = g.content_x + entry.eff_rect.0 * g.content_w;
                        let by = g.content_y + entry.eff_rect.1 * g.content_h;
                        let bw = (entry.eff_rect.2 * g.content_w).max(12.0);
                        let bh = (entry.eff_rect.3 * g.content_h).max(12.0);
                        #[cfg(target_os = "macos")]
                        {
                            // Only expose the visible underline + corner dot in CAShapeLayer mask;
                            // exposing the full transparent hit box renders solid black on macOS softbuffer.
                            rects.push((bx + 1.0, by + bh - 2.0, (bw - 2.0).max(4.0), 1.5, 0.75));
                            rects.push((bx + bw - 4.5, by + 0.5, 4.0, 4.0, 2.0));
                        }
                        #[cfg(not(target_os = "macos"))]
                        rects.push((bx, by, bw, bh, 3.0));
                    }
                }
            }
        }

        let scale = win.window().scale_factor().max(0.5) as f64;
        let quantized: Vec<QuantizedRegionRect> = rects
            .iter()
            .map(|&(x, y, w, h, r)| {
                (
                    (x * scale).round() as i32,
                    (y * scale).round() as i32,
                    (w * scale).round() as i32,
                    (h * scale).round() as i32,
                    (r * scale).round() as i32,
                )
            })
            .collect();
        let key = (scale_pct, quantized);
        if g.last_region_key.as_ref() == Some(&key) {
            return;
        }
        (rects, key)
    };

    // Only commit the region cache AFTER the native OS SetWindowRgn / XShape call
    // actually succeeded; if the HWND was not created yet, leave the cache empty so
    // the next sync retries immediately once the window is ready.
    submit_region(win, inner, &rects, Some(cache_key));
}

fn submit_region(
    win: &OverlayWindow,
    inner: &Arc<Mutex<OverlayInner>>,
    rects: &[(f64, f64, f64, f64, f64)],
    key: Option<RegionCacheKey>,
) {
    use crate::win_native::RegionResult;
    let result = crate::win_native::apply_overlay_region(win.window(), rects);
    let Ok(mut g) = inner.lock() else { return };
    match result {
        RegionResult::Submitted | RegionResult::Matched => {
            g.last_region_key = key;
            g.region_retries = 0;
            #[cfg(target_os = "macos")]
            {
                let alpha = if g.macos_peeking { 0.0 } else { 1.0 };
                drop(g);
                crate::win_native::set_macos_window_alpha(win.window(), alpha);
                crate::win_native::order_front_macos_regardless(win.window());
            }
        }
        RegionResult::Retry if g.region_retries < 3 => {
            g.last_region_key = None;
            g.region_retries += 1;
            drop(g);
            schedule_overlay_region_sync(win, inner);
        }
        RegionResult::Unsupported | RegionResult::Retry => {
            // Leave the compositor's default shape intact. No redraw loop.
            g.last_region_key = None;
        }
    }
}

// Match word-wrap boundaries and estimate glyph advances in ems. Keep long
// identifiers breakable and allow CJK text to wrap between characters.
fn glyph_units(c: char) -> f64 {
    match c {
        ' ' | '.' | ',' | ':' | ';' | '!' | 'i' | 'l' | 'I' | '|' => 0.30,
        'f' | 'j' | 'r' | 't' | '(' | ')' | '-' | '/' => 0.39,
        'm' | 'w' | 'M' | 'W' | '@' => 0.88,
        _ if c.is_ascii_uppercase() => 0.67,
        '0'..='9' => 0.57,
        _ if c.is_ascii() => 0.54,
        _ => 1.02,
    }
}

fn wrapped_lines(text: &str, capacity: f64) -> usize {
    let mut lines = 1;
    let mut used = 0.0;
    let mut gap = 0.0;
    for token in text.split_inclusive(|c: char| !c.is_ascii_alphanumeric()) {
        let word = token.trim_end();
        let width: f64 = word.chars().map(glyph_units).sum();
        if width > 0.0 {
            if used > 0.0 && used + gap + width > capacity && width <= capacity {
                lines += 1;
                used = 0.0;
            }
            if used > 0.0 {
                used += gap;
            }
            gap = 0.0;
            for c in word.chars() {
                let advance = glyph_units(c);
                if used + advance > capacity {
                    lines += 1;
                    used = 0.0;
                }
                used += advance;
            }
        }
        if token.len() != word.len() {
            gap += 0.30;
        }
    }
    lines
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
    line_h_px: f64,
) -> (f32, bool, bool) {
    let lines = lines_hint.max(1) as f64;
    let raw_line_h = h_px / lines;
    // Cap multi-line font ceiling against actual OCR member line height so wide
    // inter-line leading never inflates overlay typography above the original text.
    let line_h = if lines_hint > 1 && line_h_px > 0.0 {
        raw_line_h.min(line_h_px * 1.15)
    } else {
        raw_line_h
    };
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
            total_lines += wrapped_lines(para, avail_w / fs);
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
    fn wrapping_distinguishes_glyph_width_and_word_boundaries() {
        assert_eq!(wrapped_lines("iiiiiiiiii", 4.0), 1);
        assert_eq!(wrapped_lines("WWWWWWWWWW", 4.0), 3);
        assert_eq!(wrapped_lines("test test test", 3.3), 3);
        assert_eq!(wrapped_lines("中文测试", 2.1), 2);
    }

    #[test]
    fn fit_block_font_rejects_unreadable_tiny_box() {
        // 8px text box padded by 1px top/bottom -> 10px total height < 8.5 * 1.18 = 10.03
        let (_, _, fits_tiny_h) = fit_block_font("电源", 40.0, 10.0, 1, true, 0.0);
        assert!(!fits_tiny_h);

        // 12px Evaluation Board borrowed to 20px physical -> 13.33 logical px at 150% DPI
        let (_, _, fits_eval_150) = fit_block_font("评估板", 58.0, 13.33, 1, true, 0.0);
        assert!(fits_eval_150);

        // 24x14 compact box with two CJK chars (avail_w=20, avail_h=14, 8.5*2.04=17.34 <= 20)
        let (_, _, fits_ok) = fit_block_font("电源", 24.0, 14.0, 1, true, 0.0);
        assert!(fits_ok);

        // Normal paragraph box fits comfortably
        let (_, _, fits_para) = fit_block_font("启用后，ADC 自由运行。", 260.0, 48.0, 2, false, 0.0);
        assert!(fits_para);
    }

    #[test]
    fn fit_block_font_caps_wide_leading_multiline_block() {
        // 3-line block with 21px glyphs and 21px inter-line gaps => 105px total height.
        // Without line_h_px cap, raw line_h=35px allows ~25px font; capped at 21*1.15=24.15px => 17.5px.
        let (fs_uncapped, _, fits_u) = fit_block_font("检查页面尺寸并提取图表重建校验", 460.0, 105.0, 3, false, 0.0);
        let (fs_capped, _, fits_c) = fit_block_font("检查页面尺寸并提取图表重建校验", 460.0, 105.0, 3, false, 21.0);
        assert!(fits_u && fits_c);
        assert!(fs_uncapped >= 24.0, "expected uncapped font >= 24, got {fs_uncapped}");
        assert!(fs_capped <= 18.0, "expected capped font <= 18, got {fs_capped}");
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
            line_h_norm: 0.0,
            bg: "#ffffff".into(),
            fg: "#211f1c".into(),
            dark: false,
            bold: false,
            backdrop: None,
            text: "文件".into(),
            loading: false,
            is_qr: false,
            link_url: None,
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

        let mut between = mk(90.0, 17.0, 0.0);
        between.safe_expand = [0.0, 14.0 / 190.0, 0.0, 18.0 / 190.0];
        let (rect, _, shown, fits, _) = fit_or_expand_block(
            &between, "Find the corresponding solution", 740.0, 190.0,
        );
        assert!(shown && fits);
        assert_eq!(rect.0, between.x);
        assert_eq!(rect.2, between.w);
        assert!(rect.1 * 190.0 >= 25.99 && (rect.1 + rect.3) * 190.0 <= 75.01);
        assert!(rect.3 > between.h);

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
            line_h_norm: 0.0,
            bg: "#ffffff".into(),
            fg: "#211f1c".into(),
            dark: false,
            bold: false,
            backdrop: None,
            text: "这是一段比选框更长的中文译文".into(),
            loading: false,
            is_qr: false,
            link_url: None,
        };
        let ocr_geom = OverlayGeom {
            content_x: 0.0,
            content_y: 32.0,
            content_w: 60.0,
            content_h: 20.0,
            win_w: 220.0,
            win_h: 80.0,
            tools_pos: 0,
            is_selection: false,
        };
        let ocr_built = build_block_item(&tight, None, false, ocr_geom);
        assert!(
            !ocr_built.item.visible,
            "OCR overlay preserves original pixels on tight overflow"
        );
        assert!(
            ocr_built.item.preserved_original,
            "tight overflow OCR block should be marked preserved_original for click-to-reveal"
        );
        assert!(!ocr_built.item.revealed);
        assert!(ocr_built.pop_rect.2 >= 44.0 && ocr_built.pop_rect.3 >= 24.0);
        assert!(ocr_built.pop_rect.1 >= 32.0);

        let ocr_revealed = build_block_item(&tight, None, true, ocr_geom);
        assert!(ocr_revealed.item.preserved_original);
        assert!(ocr_revealed.item.revealed);

        let sel_geom = OverlayGeom {
            is_selection: true,
            ..ocr_geom
        };
        let sel_built = build_block_item(&tight, None, false, sel_geom);
        assert!(sel_built.item.visible, "selection overlay must always show translation");
        assert!(!sel_built.item.preserved_original);

        let mut err_blk = tight.clone();
        err_blk.text.clear();
        let sel_err = build_block_item(&err_blk, Some("网络超时"), false, sel_geom);
        assert!(sel_err.item.visible);
        assert!(sel_err.item.has_error);
    }

    #[test]
    fn overlay_status_ignores_suppressed_duplicates_and_labels_failures() {
        let mk_state = |w: f64, h: f64, text: &str, err: Option<&str>, vis: bool, pres: bool, rev: bool| {
            OverlayBlockState {
                data: OverlayBlockData {
                    idx: 0,
                    x: 0.1,
                    y: 0.1,
                    w,
                    h,
                    safe_expand: [0.0; 4],
                    lines: 1,
                    line_h_norm: 0.0,
                    bg: "#ffffff".into(),
                    fg: "#211f1c".into(),
                    dark: false,
                    bold: false,
                    backdrop: None,
                    text: text.into(),
                    loading: false,
                    is_qr: false,
                    link_url: None,
                },
                error: err.map(str::to_string),
                visible_fit: vis,
                preserved_original: pres,
                revealed: rev,
                eff_rect: (0.1, 0.1, w, h),
                pop_rect: (0.0, 0.0, 0.0, 0.0),
            }
        };

        // Suppressed 0x0 overlap duplicate must NOT show a bogus unclickable pill.
        let suppressed_only = OverlayInner {
            blocks: vec![
                mk_state(0.5, 0.2, "正常译文", None, true, false, false),
                mk_state(0.0, 0.0, "重叠残框", None, false, false, false),
            ],
            ..Default::default()
        };
        assert_eq!(compute_overlay_status(&suppressed_only), (String::new(), false, false));

        // Real translation failure shows an explicit failure count instead of "保留原图".
        let failed_only = OverlayInner {
            blocks: vec![mk_state(0.3, 0.1, "", Some("翻译超时"), false, false, false)],
            ..Default::default()
        };
        assert_eq!(
            compute_overlay_status(&failed_only),
            ("1 处翻译失败".into(), false, false)
        );

        // Preserved-original overflow block offers click-to-reveal and click-to-collapse.
        let preserved = OverlayInner {
            blocks: vec![mk_state(0.1, 0.05, "完整译文", None, false, true, false)],
            ..Default::default()
        };
        assert_eq!(
            compute_overlay_status(&preserved),
            ("另有 1 处保留原图 · 点此展开".into(), true, false)
        );
        let revealed = OverlayInner {
            blocks: vec![mk_state(0.1, 0.05, "完整译文", None, false, true, true)],
            ..Default::default()
        };
        assert_eq!(
            compute_overlay_status(&revealed),
            ("已展开 1 处原图译文 · 点此收起".into(), true, true)
        );
    }

    #[test]
    fn error_with_nonempty_text_still_counts_as_error_not_translation() {
        let ocr_geom = OverlayGeom {
            content_x: 0.0,
            content_y: 32.0,
            content_w: 300.0,
            content_h: 100.0,
            win_w: 300.0,
            win_h: 132.0,
            tools_pos: 0,
            is_selection: false,
        };
        let blk = OverlayBlockData {
            idx: 0,
            x: 0.1,
            y: 0.2,
            w: 0.5,
            h: 0.3,
            safe_expand: [0.0; 4],
            lines: 1,
            line_h_norm: 0.0,
            bg: "#ffffff".into(),
            fg: "#211f1c".into(),
            dark: false,
            bold: false,
            backdrop: None,
            text: "翻译超时".into(),
            loading: false,
            is_qr: false,
            link_url: None,
        };
        let built = build_block_item(&blk, Some("翻译超时"), false, ocr_geom);
        assert!(built.item.has_error);
        assert!(!built.item.visible);
        assert!(!built.item.preserved_original);
    }

    #[test]
    fn popout_cards_stay_within_window_bounds_and_avoid_overlap() {
        let geom = OverlayGeom::from_inner(
            &OverlayInner {
                content_x: 0.0,
                content_y: 32.0,
                content_w: 300.0,
                content_h: 100.0,
                tools_pos: 0,
                ..Default::default()
            },
            300.0,
            132.0,
        );
        assert_eq!(geom.win_h, 132.0, "top toolbar must not inflate win_h by +32");
        let mk_blk = |idx: usize, y: f64| OverlayBlockData {
            idx,
            x: 0.1,
            y,
            w: 0.05,
            h: 0.05,
            safe_expand: [0.0; 4],
            lines: 1,
            line_h_norm: 0.0,
            bg: "#ffffff".into(),
            fg: "#211f1c".into(),
            dark: false,
            bold: false,
            backdrop: None,
            text: "这是一段保留原图的完整译文".into(),
            loading: false,
            is_qr: false,
            link_url: None,
        };
        let mut b1 = build_block_item(&mk_blk(0, 0.2), None, true, geom);
        let mut b2 = build_block_item(&mk_blk(1, 0.22), None, true, geom);
        let mut placed = vec![b1.pop_rect];
        avoid_popout_overlap(&mut b2, &placed, geom);
        placed.push(b2.pop_rect);
        for &(_, py, _, ph) in &placed {
            assert!(py >= 32.0 && py + ph <= 132.0);
        }
        assert!(
            b2.pop_rect.1 >= b1.pop_rect.1 + b1.pop_rect.3
                || b2.pop_rect.1 + b2.pop_rect.3 <= b1.pop_rect.1,
            "second popout card should shift to avoid overlapping the first"
        );
        b1.item.pop_y = b1.pop_rect.1 as f32;
        assert_eq!(b1.item.pop_y, b1.pop_rect.1 as f32);
    }

    #[test]
    fn selection_overlay_preserves_truncation_notice_and_qr_excluded_from_progress() {
        let mk_blk = |loading: bool, is_qr: bool| OverlayBlockState {
            data: OverlayBlockData {
                idx: 0,
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
                safe_expand: [0.0; 4],
                lines: 1,
                line_h_norm: 0.0,
                bg: "#ffffff".into(),
                fg: "#211f1c".into(),
                dark: false,
                bold: false,
                backdrop: None,
                text: if loading { String::new() } else { "译文".into() },
                loading,
                is_qr,
                link_url: None,
            },
            error: None,
            visible_fit: !loading,
            preserved_original: false,
            revealed: false,
            eff_rect: (0.0, 0.0, 1.0, 1.0),
            pop_rect: (0.0, 0.0, 0.0, 0.0),
        };

        let notice = "原文超过 8000 字，仅翻译前 8000 字".to_string();
        let loading_sel = OverlayInner {
            is_selection: true,
            selection_notice: notice.clone(),
            blocks: vec![mk_blk(true, false)],
            ..Default::default()
        };
        assert_eq!(
            compute_overlay_status(&loading_sel),
            (format!("正在翻译… · {notice}"), false, false)
        );
        let done_sel = OverlayInner {
            is_selection: true,
            selection_notice: notice.clone(),
            blocks: vec![mk_blk(false, false)],
            ..Default::default()
        };
        assert_eq!(compute_overlay_status(&done_sel), (notice, false, false));

        // QR blocks must not count toward OCR translation progress.
        let mixed_qr = OverlayInner {
            is_selection: false,
            blocks: vec![mk_blk(true, false), mk_blk(false, true)],
            ..Default::default()
        };
        assert_eq!(
            compute_overlay_status(&mixed_qr),
            ("正在翻译 0/1".into(), false, false)
        );
    }
}
