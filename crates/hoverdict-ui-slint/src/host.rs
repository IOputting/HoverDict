//! `SlintHost`: implements `hoverdict_core::ui_host::UiHost` on top of Slint's main event loop.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[cfg(not(target_os = "macos"))]
use hoverdict_core::geometry::monitor_scale_at;
use hoverdict_core::geometry::{
    persist_window_geom, place_avoiding_cursor, resolve_saved_geometry, MonitorRect,
};
use hoverdict_core::platform::cursor::probe_exact_cursor;
use hoverdict_core::services::TranslationResult;
use hoverdict_core::state::ThemeInfo;
use hoverdict_core::ui_host::{
    compute_overlay_layout, resolve_dark, AppContext, OverlayBlockUpdate, OverlayLayout, UiEvent,
    UiHost, WindowId,
};
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{CloseRequestResponse, ComponentHandle};

use crate::hover::HoverController;
use crate::mini::MiniController;
use crate::overlay::OverlayController;
use crate::pop::PopController;
use crate::settings::SettingsController;
use crate::win_native::{
    apply_native_win_icon, apply_rounded_region, apply_rounded_region_phys,
    apply_window_titlebar_theme, configure_popup_window, configure_toast_window,
    enumerate_monitors_os, force_activate_overlay, is_window_iconic, position_popup_window,
    read_available_monitors, read_window_inner_geom, read_window_outer_rect,
    set_window_logical_size, set_window_pos_and_size_phys, trim_process_working_set,
};
use crate::{HoverWindow, MiniWindow, OverlayWindow, PopWindow, SettingsWindow, Theme, ToastWindow};

#[cfg(target_os = "linux")]
use crate::SnipWindow;

// Use the same physical key positions as the macOS global listener. Option
// can otherwise turn the recorded letter into a symbol or a dead key.
#[cfg(any(target_os = "macos", test))]
fn mac_recording_key(key: winit::keyboard::PhysicalKey) -> Option<&'static str> {
    use winit::keyboard::{KeyCode::*, PhysicalKey};
    let PhysicalKey::Code(code) = key else { return None };
    Some(match code {
        KeyA => "A",
        KeyB => "B",
        KeyC => "C",
        KeyD => "D",
        KeyE => "E",
        KeyF => "F",
        KeyG => "G",
        KeyH => "H",
        KeyI => "I",
        KeyJ => "J",
        KeyK => "K",
        KeyL => "L",
        KeyM => "M",
        KeyN => "N",
        KeyO => "O",
        KeyP => "P",
        KeyQ => "Q",
        KeyR => "R",
        KeyS => "S",
        KeyT => "T",
        KeyU => "U",
        KeyV => "V",
        KeyW => "W",
        KeyX => "X",
        KeyY => "Y",
        KeyZ => "Z",
        Digit0 => "0",
        Digit1 => "1",
        Digit2 => "2",
        Digit3 => "3",
        Digit4 => "4",
        Digit5 => "5",
        Digit6 => "6",
        Digit7 => "7",
        Digit8 => "8",
        Digit9 => "9",
        _ => return None,
    })
}

#[test]
fn mac_records_option_shortcuts_by_position() {
    use winit::keyboard::{KeyCode, PhysicalKey};
    assert_eq!(mac_recording_key(PhysicalKey::Code(KeyCode::KeyT)), Some("T"));
    assert_eq!(mac_recording_key(PhysicalKey::Code(KeyCode::Digit5)), Some("5"));
    assert_eq!(mac_recording_key(PhysicalKey::Code(KeyCode::AltLeft)), None);
}

// Legacy macOS "mini" entries contain untagged physical pixels. Keep them for
// rollback, but start fresh in points without guessing the previous display.
const MINI_GEOMETRY: &str = if cfg!(target_os = "macos") {
    "mini_macos_points_v1"
} else {
    "mini"
};

#[derive(Clone, Copy, Debug, Default)]
struct WindowSnap {
    visible: bool,
    focused: bool,
    minimized: bool,
    outer_rect: Option<(i32, i32, i32, i32, f64)>,
}

struct WindowCache {
    snaps: Mutex<HashMap<WindowId, WindowSnap>>,
    monitors: Mutex<Vec<MonitorRect>>,
    mini_show_gen: AtomicU64,
    hover_show_token: AtomicU64,
    #[cfg(target_os = "macos")]
    last_display_probe: Mutex<Option<std::time::Instant>>,
}

impl WindowCache {
    fn new() -> Self {
        Self {
            snaps: Mutex::new(HashMap::new()),
            monitors: Mutex::new(Vec::new()),
            mini_show_gen: AtomicU64::new(0),
            hover_show_token: AtomicU64::new(0),
            #[cfg(target_os = "macos")]
            last_display_probe: Mutex::new(None),
        }
    }

    fn bump_mini_show_gen(&self) -> u64 {
        self.mini_show_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn mini_show_gen(&self) -> u64 {
        self.mini_show_gen.load(Ordering::SeqCst)
    }

    fn bump_hover_show_token(&self) -> u64 {
        self.hover_show_token.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn hover_show_token(&self) -> u64 {
        self.hover_show_token.load(Ordering::SeqCst)
    }

    fn set_visible(&self, id: WindowId, visible: bool) {
        if let Ok(mut m) = self.snaps.lock() {
            let e = m.entry(id).or_default();
            e.visible = visible;
            if !visible {
                e.focused = false;
            }
        }
    }

    fn is_visible(&self, id: WindowId) -> bool {
        self.snaps
            .lock()
            .ok()
            .and_then(|m| m.get(&id).map(|s| s.visible))
            .unwrap_or(false)
    }

    fn set_focused(&self, id: WindowId, focused: bool) {
        if let Ok(mut m) = self.snaps.lock() {
            m.entry(id).or_default().focused = focused;
        }
    }

    fn set_minimized(&self, id: WindowId, minimized: bool) {
        if let Ok(mut m) = self.snaps.lock() {
            m.entry(id).or_default().minimized = minimized;
        }
    }

    fn is_minimized(&self, id: WindowId) -> bool {
        self.snaps
            .lock()
            .ok()
            .and_then(|m| m.get(&id).map(|s| s.minimized))
            .unwrap_or(false)
    }

    fn any_window_visible(&self) -> bool {
        self.snaps
            .lock()
            .ok()
            .map(|m| m.values().any(|s| s.visible && !s.minimized))
            .unwrap_or(false)
    }

    fn set_outer_rect(&self, id: WindowId, rect: Option<(i32, i32, i32, i32, f64)>) {
        if let Ok(mut m) = self.snaps.lock() {
            m.entry(id).or_default().outer_rect = rect;
        }
    }

    fn set_monitors(&self, mons: Vec<MonitorRect>) {
        if !mons.is_empty() {
            if let Ok(mut g) = self.monitors.lock() {
                *g = mons;
            }
        }
    }
}

struct SlintUiRegistry {
    ctx: Arc<AppContext>,
    cache: Arc<WindowCache>,
    mini: Option<(MiniWindow, MiniController)>,
    pop: Option<(PopWindow, PopController)>,
    pop_show_gen: u64,
    toast: Option<ToastWindow>,
    toast_gen: u64,
    hover: Option<(HoverWindow, HoverController)>,
    overlay: Option<(OverlayWindow, OverlayController)>,
    settings: Option<(SettingsWindow, SettingsController)>,
    hover_target_pos: Option<(i32, i32)>,
    hover_show_gen: u64,
    overlay_target_rect: Option<(i32, i32, i32, i32)>,
    #[cfg(target_os = "linux")]
    snips: Vec<SnipWindow>,
}

thread_local! {
    static UI_REG: RefCell<Option<SlintUiRegistry>> = const { RefCell::new(None) };
}

struct PendingTranslateResults {
    by_service: Mutex<HashMap<String, TranslationResult>>,
    drain_scheduled: AtomicBool,
}

impl PendingTranslateResults {
    fn new() -> Self {
        Self {
            by_service: Mutex::new(HashMap::new()),
            drain_scheduled: AtomicBool::new(false),
        }
    }

    /// Coalesce latest streaming/final result per service. Returns `true` if the
    /// caller should schedule a UI-thread drain.
    fn enqueue(&self, res: TranslationResult) -> bool {
        if let Ok(mut map) = self.by_service.lock() {
            let should_insert = match map.get(&res.service_id) {
                None => true,
                Some(existing) => {
                    if res.query_id > existing.query_id {
                        true
                    } else if res.query_id < existing.query_id {
                        false
                    } else if res.attempt_id > existing.attempt_id {
                        true
                    } else if res.attempt_id < existing.attempt_id {
                        false
                    } else {
                        let existing_final = existing.is_finished && !existing.is_streaming;
                        let incoming_final = res.is_finished && !res.is_streaming;
                        !existing_final || incoming_final
                    }
                }
            };
            if should_insert {
                map.insert(res.service_id.clone(), res);
            }
        }
        self.drain_scheduled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    fn drain(&self) -> Vec<TranslationResult> {
        self.drain_scheduled.store(false, Ordering::SeqCst);
        self.by_service
            .lock()
            .map(|mut map| map.drain().map(|(_, v)| v).collect())
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct OverlayUpdateQueue {
    seq: u64,
    updates: Vec<OverlayBlockUpdate>,
    idx_pos: HashMap<usize, usize>,
}

struct PendingOverlayUpdates {
    queue: Mutex<OverlayUpdateQueue>,
    drain_scheduled: AtomicBool,
}

impl PendingOverlayUpdates {
    fn new() -> Self {
        Self {
            queue: Mutex::new(OverlayUpdateQueue::default()),
            drain_scheduled: AtomicBool::new(false),
        }
    }

    /// Coalesce overlay block updates per `(seq, idx)` so burst batch completions drain in a
    /// single UI-thread wakeup and single region sync.
    fn enqueue(&self, upd: OverlayBlockUpdate) -> bool {
        if let Ok(mut q) = self.queue.lock() {
            if upd.seq < q.seq {
                return false;
            }
            if upd.seq > q.seq {
                q.seq = upd.seq;
                q.updates.clear();
                q.idx_pos.clear();
            }
            if let Some(&pos) = q.idx_pos.get(&upd.idx) {
                q.updates[pos] = upd;
            } else {
                let pos = q.updates.len();
                q.idx_pos.insert(upd.idx, pos);
                q.updates.push(upd);
            }
        }
        self.drain_scheduled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    fn drain(&self) -> Vec<OverlayBlockUpdate> {
        self.drain_scheduled.store(false, Ordering::SeqCst);
        self.queue
            .lock()
            .map(|mut q| {
                q.idx_pos.clear();
                std::mem::take(&mut q.updates)
            })
            .unwrap_or_default()
    }
}

pub struct SlintHost {
    cache: Arc<WindowCache>,
    ctx_slot: OnceLock<std::sync::Weak<AppContext>>,
    pending_results: Arc<PendingTranslateResults>,
    pending_overlay_updates: Arc<PendingOverlayUpdates>,
}

impl SlintHost {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            cache: Arc::new(WindowCache::new()),
            ctx_slot: OnceLock::new(),
            pending_results: Arc::new(PendingTranslateResults::new()),
            pending_overlay_updates: Arc::new(PendingOverlayUpdates::new()),
        })
    }

    pub fn bind_context(&self, ctx: Arc<AppContext>) {
        let _ = self.ctx_slot.set(Arc::downgrade(&ctx));
        let cache = Arc::clone(&self.cache);
        UI_REG.with(|cell| {
            let mut reg = SlintUiRegistry {
                ctx,
                cache,
                mini: None,
                pop: None,
                pop_show_gen: 0,
                toast: None,
                toast_gen: 0,
                hover: None,
                overlay: None,
                settings: None,
                hover_target_pos: None,
                hover_show_gen: 0,
                overlay_target_rect: None,
                #[cfg(target_os = "linux")]
                snips: Vec::new(),
            };
            reg.ensure_mini();
            let cfg = reg.ctx.state.config_snapshot();
            reg.apply_theme(&ThemeInfo {
                dark: resolve_dark(&cfg),
                font_size: cfg.font_size,
            });
            *cell.borrow_mut() = Some(reg);
        });
    }
}

pub(crate) fn hide_hover_on_ui_thread(expected_seq: u64) {
    UI_REG.with(|cell| {
        if let Some(reg) = cell.borrow_mut().as_mut() {
            if reg.ctx.state.hover.cancel_if_seq(expected_seq) {
                reg.ctx.maybe_stop_tts();
                reg.hide_window_now(WindowId::Hover);
            }
        }
    });
}

// AppKit may not deliver CursorLeft if an inactive popup resizes under the
// pointer. Only sample while this specific presentation is still visible.
#[cfg(target_os = "macos")]
fn watch_hover_pointer(show_gen: u64) {
    slint::Timer::single_shot(Duration::from_millis(120), move || {
        UI_REG.with(|cell| {
            let reg = cell.borrow();
            let Some(reg) = reg.as_ref() else { return };
            if reg.hover_show_gen != show_gen || !reg.cache.is_visible(WindowId::Hover) {
                return;
            }
            let Some((win, ctrl)) = &reg.hover else { return };
            if let (Some((x, y)), Some((l, t, w, h, _))) = (
                hoverdict_core::platform::cursor::query_pointer_fast(),
                read_window_outer_rect(win.window()),
            ) {
                let inside = (l..l + w).contains(&x) && (t..t + h).contains(&y);
                ctrl.set_hovered(&reg.ctx, inside);
            }
            watch_hover_pointer(show_gen);
        });
    });
}

fn apply_dpi_inner_size<W: ComponentHandle>(weak_w: &slint::Weak<W>, tw: u32, th: u32) {
    if let Some(w) = weak_w.upgrade() {
        let _ = w.window().with_winit_window(|ww2| {
            let cur = ww2.inner_size();
            if (cur.width as i32 - tw as i32).abs() > 3 || (cur.height as i32 - th as i32).abs() > 3
            {
                let _ = ww2.request_inner_size(winit::dpi::PhysicalSize::new(tw, th));
            }
        });
        // On Windows, let winit's `WM_SIZE` synchronize softbuffer & Slint's SoftwareRenderer
        // atomically instead of calling `win.set_size(...)` ahead of the OS resize, which can
        // cause a temporary stride mismatch (visual scanline distortion).
        #[cfg(target_os = "macos")]
        w.window().set_size(slint::PhysicalSize::new(tw, th));
        w.window().request_redraw();
    }
}

fn platform_default_font() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Microsoft YaHei UI"
    }
    #[cfg(target_os = "macos")]
    {
        "PingFang SC"
    }
    #[cfg(target_os = "linux")]
    {
        "Noto Sans CJK SC"
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        "sans-serif"
    }
}

fn release_hover_edit_modifiers(win: &slint::Window, include_shift: bool) {
    use slint::platform::{Key, WindowEvent};
    for key in [
        Key::Control,
        Key::ControlR,
        Key::Alt,
        Key::AltGr,
        Key::Meta,
        Key::MetaR,
    ] {
        win.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    }
    if include_shift {
        for key in [Key::Shift, Key::ShiftR] {
            win.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        }
    }
}

fn is_small_click_movement(press: Option<(f64, f64)>, release: Option<(f64, f64)>) -> bool {
    match (press, release) {
        (Some((x0, y0)), Some((x1, y1))) => (x1 - x0).hypot(y1 - y0) <= 6.0,
        _ => true,
    }
}

fn is_backspace_key(event: &winit::event::KeyEvent) -> bool {
    event.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Backspace)
        || event.physical_key
            == winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Backspace)
}

impl SlintUiRegistry {
    fn apply_theme(&self, theme: &ThemeInfo) {
        let font = platform_default_font();
        if let Some((w, ctrl)) = &self.mini {
            let g = w.global::<Theme>();
            g.set_dark(theme.dark);
            g.set_font_size(theme.font_size as f32);
            g.set_font_family(font.into());
            apply_window_titlebar_theme(w.window(), theme.dark);
            let visible =
                self.cache.is_visible(WindowId::Mini) && !self.cache.is_minimized(WindowId::Mini);
            ctrl.on_font_size_changed(w, &self.ctx, theme.font_size, visible);
        }
        if let Some((w, _)) = &self.pop {
            let g = w.global::<Theme>();
            g.set_dark(theme.dark);
            g.set_font_size(theme.font_size as f32);
            g.set_font_family(font.into());
        }
        if let Some(w) = &self.toast {
            let g = w.global::<Theme>();
            g.set_dark(theme.dark);
            g.set_font_size(theme.font_size as f32);
            g.set_font_family(font.into());
        }
        if let Some((w, _)) = &self.hover {
            let g = w.global::<Theme>();
            g.set_dark(theme.dark);
            g.set_font_size(theme.font_size as f32);
            g.set_font_family(font.into());
        }
        if let Some((w, _)) = &self.overlay {
            let g = w.global::<Theme>();
            // Keep overlay's `dark` synced to the captured region luminance (set in OverlayController::apply_state)
            g.set_font_size(theme.font_size as f32);
            g.set_font_family(font.into());
        }
        if let Some((w, _)) = &self.settings {
            let g = w.global::<Theme>();
            g.set_dark(theme.dark);
            g.set_font_size(theme.font_size as f32);
            g.set_font_family(font.into());
            apply_window_titlebar_theme(w.window(), theme.dark);
        }
    }

    fn ensure_mini(&mut self) {
        if self.mini.is_some() {
            return;
        }
        let Ok(win) = MiniWindow::new() else { return };
        let ctrl = MiniController::attach(&win, Arc::clone(&self.ctx));

        {
            win.window().on_close_requested(move || {
                let handled = UI_REG.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut() {
                        if let Some(reg) = guard.as_mut() {
                            reg.hide_mini_now();
                            return true;
                        }
                    }
                    false
                });
                if !handled {
                    let _ = slint::invoke_from_event_loop(|| {
                        UI_REG.with(|cell| {
                            if let Some(reg) = cell.borrow_mut().as_mut() {
                                reg.hide_mini_now();
                            }
                        });
                    });
                }
                CloseRequestResponse::KeepWindowShown
            });
        }
        {
            let ctx_c = Arc::clone(&self.ctx);
            let cache_c = Arc::clone(&self.cache);
            let weak = win.as_weak();
            // Track logical size across mixed-DPI monitor drags so moving between
            // e.g. 150% and 100% monitors preserves exact visual size and restores cleanly.
            let dpi_state = std::cell::Cell::new((440.0f64, 380.0f64, 0.0f64));
            let last_layout_lw = std::cell::Cell::new(0.0f64);
            let dpi_guard_until = std::cell::Cell::new(None::<std::time::Instant>);
            let dpi_gen = Arc::new(AtomicU64::new(0));
            let blur_gen = Arc::new(AtomicU64::new(0));
            let chrome_applied = std::cell::Cell::new(false);
            win.window().on_winit_window_event(move |ww, ev| {
                if !chrome_applied.replace(true) {
                    apply_native_win_icon(ww);
                    apply_window_titlebar_theme(ww, resolve_dark(&ctx_c.state.config_snapshot()));
                }
                match ev {
                    winit::event::WindowEvent::MouseInput {
                        state: winit::event::ElementState::Pressed,
                        ..
                    } => {
                        ctx_c.state.mark_internal_click("mini");
                    }
                    winit::event::WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                        let new_sf = (*scale_factor).max(0.5);
                        let (mut lw, mut lh, old_sf) = dpi_state.get();
                        if old_sf <= 0.1 {
                            let sz = ww.size();
                            let prev_sf = (ww.scale_factor() as f64).max(0.5);
                            lw = (sz.width as f64 / prev_sf).clamp(280.0, 1920.0);
                            lh = (sz.height as f64 / prev_sf).clamp(190.0, 1200.0);
                        }
                        dpi_state.set((lw, lh, new_sf));
                        dpi_guard_until
                            .set(Some(std::time::Instant::now() + Duration::from_millis(450)));
                        ctx_c.state.mini.mark_geom_changed();
                        let tw = (lw * new_sf).round().clamp(280.0 * new_sf, 3840.0) as u32;
                        let th = (lh * new_sf).round().clamp(190.0 * new_sf, 2160.0) as u32;
                        apply_dpi_inner_size(&weak, tw, th);
                        let g_now = dpi_gen.fetch_add(1, Ordering::SeqCst) + 1;
                        let dpi_gen_c = Arc::clone(&dpi_gen);
                        let weak_dpi = weak.clone();
                        hoverdict_core::runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(60)).await;
                            if dpi_gen_c.load(Ordering::SeqCst) != g_now {
                                return;
                            }
                            let _ = slint::invoke_from_event_loop(move || {
                                if dpi_gen_c.load(Ordering::SeqCst) == g_now {
                                    apply_dpi_inner_size(&weak_dpi, tw, th);
                                }
                            });
                        });
                    }
                    winit::event::WindowEvent::Moved(_)
                    | winit::event::WindowEvent::Resized(_) => {
                        let was_min = cache_c.is_minimized(WindowId::Mini);
                        let is_min = is_window_iconic(ww);
                        cache_c.set_minimized(WindowId::Mini, is_min);
                        if !is_min {
                            let mut restored_from_min = false;
                            let in_dpi_guard = dpi_guard_until
                                .get()
                                .map(|t| std::time::Instant::now() < t)
                                .unwrap_or(false);
                            if let winit::event::WindowEvent::Resized(new_sz) = ev {
                                if new_sz.width > 0 && new_sz.height > 0 {
                                    if was_min {
                                        restored_from_min = true;
                                        cache_c.set_visible(WindowId::Mini, true);
                                    }
                                    if !in_dpi_guard {
                                        let cur_sf = (ww.scale_factor() as f64).max(0.5);
                                        let (_, _, last_sf) = dpi_state.get();
                                        if last_sf <= 0.1 || (cur_sf - last_sf).abs() < 0.01 {
                                            let next_lw = (new_sz.width as f64 / cur_sf)
                                                .clamp(280.0, 1920.0);
                                            dpi_state.set((
                                                next_lw,
                                                (new_sz.height as f64 / cur_sf)
                                                    .clamp(190.0, 1200.0),
                                                cur_sf,
                                            ));
                                            let prev_layout_lw = last_layout_lw.get();
                                            if restored_from_min
                                                || (next_lw - prev_layout_lw).abs() >= 10.0
                                            {
                                                last_layout_lw.set(next_lw);
                                                let _ = slint::invoke_from_event_loop(move || {
                                                    UI_REG.with(|cell| {
                                                        if let Some(reg) = cell.borrow().as_ref() {
                                                            if let Some((w, ctrl)) = &reg.mini {
                                                                if !reg.cache.is_visible(WindowId::Mini)
                                                                    || reg.cache.is_minimized(WindowId::Mini)
                                                                {
                                                                    ctrl.mark_layout_dirty();
                                                                    return;
                                                                }
                                                                if restored_from_min {
                                                                    if !ctrl.sync_on_show(w, &reg.ctx) {
                                                                        ctrl.on_resized(w, &reg.ctx);
                                                                    }
                                                                } else {
                                                                    ctrl.on_resized(w, &reg.ctx);
                                                                }
                                                                w.window().request_redraw();
                                                            }
                                                        }
                                                    });
                                                });
                                            }
                                        } else if restored_from_min {
                                            let _ = slint::invoke_from_event_loop(|| {
                                                UI_REG.with(|cell| {
                                                    if let Some(reg) = cell.borrow().as_ref() {
                                                        if let Some((w, ctrl)) = &reg.mini {
                                                            if !ctrl.sync_on_show(w, &reg.ctx) {
                                                                ctrl.on_resized(w, &reg.ctx);
                                                            }
                                                            w.window().request_redraw();
                                                        }
                                                    }
                                                });
                                            });
                                        }
                                    } else if restored_from_min {
                                        ww.request_redraw();
                                    }
                                }
                            }
                            ctx_c.state.mini.mark_geom_changed();
                            if let Some(w) = weak.upgrade() {
                                cache_c.set_outer_rect(
                                    WindowId::Mini,
                                    read_window_outer_rect(w.window()),
                                );
                                if cache_c.is_visible(WindowId::Mini) {
                                    if let Some(geom) = read_window_inner_geom(w.window()) {
                                        persist_window_geom(
                                            Arc::clone(&ctx_c.state),
                                            MINI_GEOMETRY,
                                            geom,
                                            false,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    winit::event::WindowEvent::ThemeChanged(theme) => {
                        let cfg = ctx_c.state.config_snapshot();
                        if cfg.theme == "auto" {
                            ctx_c.ui.emit(UiEvent::ThemeChanged(ThemeInfo {
                                dark: matches!(theme, winit::window::Theme::Dark),
                                font_size: cfg.font_size,
                            }));
                        }
                    }
                    winit::event::WindowEvent::Focused(focused) => {
                        cache_c.set_focused(WindowId::Mini, *focused);
                        let is_min = is_window_iconic(ww);
                        cache_c.set_minimized(WindowId::Mini, is_min);
                        if *focused {
                            blur_gen.fetch_add(1, Ordering::SeqCst);
                            if let Some(w) = weak.upgrade() {
                                if w.get_query_text().trim().is_empty() {
                                    w.invoke_focus_input();
                                } else {
                                    w.invoke_focus_root();
                                }
                            }
                        } else if !is_min {
                            let pinned = ctx_c.state.mini.pinned.load(Ordering::SeqCst);
                            let shown_age = ctx_c.state.mini.shown_age();
                            let geom_age = ctx_c.state.mini.geom_age();
                            let auto_hide = ctx_c.state.config_snapshot().mini_auto_hide;
                            if auto_hide
                                && !pinned
                                && shown_age > Duration::from_millis(650)
                                && geom_age > Duration::from_millis(650)
                            {
                                // Defer blur-hide slightly so OS minimize transitions (which fire
                                // Focused(false) right before WM_SIZE SIZE_MINIMIZED) are never
                                // mistaken for a regular focus loss.
                                let expected_show_gen = cache_c.mini_show_gen();
                                let expected_blur_gen = blur_gen.fetch_add(1, Ordering::SeqCst) + 1;
                                let blur_gen_c = Arc::clone(&blur_gen);
                                slint::Timer::single_shot(Duration::from_millis(80), move || {
                                    if blur_gen_c.load(Ordering::SeqCst) != expected_blur_gen {
                                        return;
                                    }
                                    UI_REG.with(|cell| {
                                        let Ok(mut guard) = cell.try_borrow_mut() else { return };
                                        let Some(reg) = guard.as_mut() else { return };
                                        if reg.cache.mini_show_gen() != expected_show_gen
                                            || !reg.cache.is_visible(WindowId::Mini)
                                            || reg.cache.is_minimized(WindowId::Mini)
                                        {
                                            return;
                                        }
                                        let focused_now = reg
                                            .cache
                                            .snaps
                                            .lock()
                                            .ok()
                                            .and_then(|m| m.get(&WindowId::Mini).map(|s| s.focused))
                                            .unwrap_or(false);
                                        if focused_now {
                                            return;
                                        }
                                        if let Some((win, _)) = &reg.mini {
                                            if is_window_iconic(win.window()) {
                                                reg.cache.set_minimized(WindowId::Mini, true);
                                                return;
                                            }
                                        }
                                        let st = &reg.ctx.state;
                                        if st.config_snapshot().mini_auto_hide
                                            && !st.mini.pinned.load(Ordering::SeqCst)
                                            && st.mini.shown_age() > Duration::from_millis(650)
                                            && st.mini.geom_age() > Duration::from_millis(650)
                                        {
                                            reg.hide_mini_now();
                                        }
                                    });
                                });
                            }
                        }
                    }
                    _ => {}
                }
                EventResult::Propagate
            });
        }

        // Seed monitor cache once winit window exists
        let mons = read_available_monitors(win.window());
        self.cache.set_monitors(mons);
        self.mini = Some((win, ctrl));
    }

    fn ensure_pop(&mut self) {
        if self.pop.is_some() {
            return;
        }
        let Ok(win) = PopWindow::new() else { return };
        let cfg = self.ctx.state.config_snapshot();
        let g = win.global::<Theme>();
        g.set_dark(resolve_dark(&cfg));
        g.set_font_size(cfg.font_size as f32);
        g.set_font_family(platform_default_font().into());
        let ctrl = PopController::attach(&win, Arc::clone(&self.ctx));
        {
            let ctx_c = Arc::clone(&self.ctx);
            let cache_c = Arc::clone(&self.cache);
            let weak = win.as_weak();
            let native_configured = std::cell::Cell::new(false);
            win.window().on_winit_window_event(move |ww, ev| {
                if !native_configured.replace(true) {
                    configure_popup_window(ww, false);
                }
                match ev {
                    winit::event::WindowEvent::MouseInput {
                        state: winit::event::ElementState::Pressed,
                        ..
                    } => {
                        ctx_c.state.mark_internal_click("pop");
                    }
                    winit::event::WindowEvent::Resized(_)
                    | winit::event::WindowEvent::ScaleFactorChanged { .. } => {
                        if let Some(w) = weak.upgrade() {
                            apply_rounded_region(w.window(), 9.0, 2.0);
                            cache_c
                                .set_outer_rect(WindowId::Pop, read_window_outer_rect(w.window()));
                        }
                    }
                    _ => {}
                }
                EventResult::Propagate
            });
        }
        self.pop = Some((win, ctrl));
    }

    fn ensure_hover(&mut self) {
        if self.hover.is_some() {
            return;
        }
        let Ok(win) = HoverWindow::new() else { return };
        let cfg = self.ctx.state.config_snapshot();
        let g = win.global::<Theme>();
        g.set_dark(resolve_dark(&cfg));
        g.set_font_size(cfg.font_size as f32);
        g.set_font_family(platform_default_font().into());
        win.set_opaque_card(cfg!(target_os = "macos"));
        let ctrl = HoverController::attach(&win, Arc::clone(&self.ctx));
        {
            let ctx_c = Arc::clone(&self.ctx);
            let cache_c = Arc::clone(&self.cache);
            let weak = win.as_weak();
            let pointer = ctrl.clone();
            let native_configured = std::cell::Cell::new(false);
            let last_cursor_pos: std::cell::Cell<Option<(f64, f64)>> = std::cell::Cell::new(None);
            let edit_entry_press_pos: std::cell::Cell<Option<(f64, f64)>> =
                std::cell::Cell::new(None);
            let clear_sel_on_release = std::cell::Cell::new(false);
            win.window().on_winit_window_event(move |ww, ev| {
                if !native_configured.replace(true) {
                    configure_popup_window(ww, false);
                }
                match ev {
                    winit::event::WindowEvent::CursorEntered { .. }
                    | winit::event::WindowEvent::CursorMoved { .. }
                    | winit::event::WindowEvent::CursorLeft { .. } => {
                        if let winit::event::WindowEvent::CursorMoved { position, .. } = ev {
                            last_cursor_pos.set(Some((position.x, position.y)));
                        }
                        if cache_c.is_visible(WindowId::Hover) {
                            let inside = !matches!(ev, winit::event::WindowEvent::CursorLeft { .. });
                            pointer.set_hovered(&ctx_c, inside);
                        }
                    }
                    winit::event::WindowEvent::MouseInput {
                        state: winit::event::ElementState::Pressed,
                        button,
                        ..
                    } => {
                        ctx_c.state.mark_internal_click("hover");
                        if *button == winit::event::MouseButton::Left
                            && !ctx_c.state.hover.editing.load(Ordering::SeqCst)
                        {
                            // Clear any held/stale hover trigger modifiers (Ctrl/Alt/Shift/Meta)
                            // before Slint handles PointerDown so clicking into `word-input` never
                            // acts like Shift+Click (selecting 0..cursor).
                            release_hover_edit_modifiers(ww, true);
                            clear_sel_on_release.set(true);
                            edit_entry_press_pos.set(last_cursor_pos.get());
                        }
                    }
                    winit::event::WindowEvent::MouseInput {
                        state: winit::event::ElementState::Released,
                        button: winit::event::MouseButton::Left,
                        ..
                    } => {
                        if clear_sel_on_release.replace(false)
                            && ctx_c.state.hover.editing.load(Ordering::SeqCst)
                            && is_small_click_movement(
                                edit_entry_press_pos.replace(None),
                                last_cursor_pos.get(),
                            )
                        {
                            let weak_c = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak_c.upgrade() {
                                    w.invoke_clear_word_selection();
                                }
                            });
                        } else {
                            edit_entry_press_pos.set(None);
                        }
                    }
                    winit::event::WindowEvent::Focused(true) => {
                        if ctx_c.state.hover.editing.load(Ordering::SeqCst) {
                            release_hover_edit_modifiers(ww, true);
                            if clear_sel_on_release.get() {
                                if let Some(w) = weak.upgrade() {
                                    w.invoke_clear_word_selection();
                                }
                            }
                        }
                    }
                    winit::event::WindowEvent::KeyboardInput { event, .. }
                        if event.state == winit::event::ElementState::Pressed
                            && is_backspace_key(event)
                            && ctx_c.state.hover.editing.load(Ordering::SeqCst) =>
                    {
                        // Hover lookup is typically triggered with Ctrl (or Alt/Meta on macOS),
                        // and non-activatable popups can also retain stale modifier state across
                        // activation. Clear word-delete modifiers before Backspace propagates so
                        // pressing Backspace in `word-input` deletes one character instead of
                        // wiping everything before the cursor.
                        release_hover_edit_modifiers(ww, false);
                    }
                    winit::event::WindowEvent::Resized(_)
                    | winit::event::WindowEvent::ScaleFactorChanged { .. } => {
                        if let Some(w) = weak.upgrade() {
                            apply_rounded_region(w.window(), 12.0, 2.0);
                            cache_c.set_outer_rect(
                                WindowId::Hover,
                                read_window_outer_rect(w.window()),
                            );
                        }
                    }
                    _ => {}
                }
                EventResult::Propagate
            });
        }
        self.hover = Some((win, ctrl));
    }

    fn ensure_overlay(&mut self) {
        if self.overlay.is_some() {
            return;
        }
        let Ok(win) = OverlayWindow::new() else { return };
        let cfg = self.ctx.state.config_snapshot();
        let g = win.global::<Theme>();
        g.set_dark(resolve_dark(&cfg));
        g.set_font_size(cfg.font_size as f32);
        g.set_font_family(platform_default_font().into());
        let ctrl = OverlayController::attach(&win, Arc::clone(&self.ctx));
        {
            let ctx_c = Arc::clone(&self.ctx);
            let cache_c = Arc::clone(&self.cache);
            win.window().on_close_requested(move || {
                ctx_c.state.overlay.reset();
                cache_c.set_visible(WindowId::Overlay, false);
                let _ = slint::invoke_from_event_loop(|| {
                    UI_REG.with(|cell| {
                        if let Some(reg) = cell.borrow_mut().as_mut() {
                            if !reg.cache.is_visible(WindowId::Overlay) {
                                reg.destroy_window_now(WindowId::Overlay);
                            }
                        }
                    });
                });
                CloseRequestResponse::HideWindow
            });
        }
        {
            let ctx_c = Arc::clone(&self.ctx);
            let cache_c = Arc::clone(&self.cache);
            let weak = win.as_weak();
            let native_configured = std::cell::Cell::new(false);
            #[cfg(target_os = "macos")]
            let local_space_down = std::cell::Cell::new(false);
            #[cfg(target_os = "macos")]
            let local_mods = std::cell::Cell::new(winit::keyboard::ModifiersState::empty());
            win.window().on_winit_window_event(move |ww, ev| {
                if !native_configured.replace(true) {
                    configure_popup_window(ww, true);
                }
                match ev {
                    #[cfg(target_os = "macos")]
                    winit::event::WindowEvent::ModifiersChanged(mods) => {
                        local_mods.set(mods.state());
                    }
                    #[cfg(target_os = "macos")]
                    winit::event::WindowEvent::KeyboardInput { event, .. }
                        if event.physical_key
                            == winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Space) =>
                    {
                        match event.state {
                            winit::event::ElementState::Pressed => {
                                if !event.repeat && local_mods.get().is_empty() {
                                    local_space_down.set(true);
                                    if let Some(w) = weak.upgrade() {
                                        UI_REG.with(|cell| {
                                            if let Some(reg) = cell.borrow().as_ref() {
                                                if let Some((_, ctrl)) = &reg.overlay {
                                                    ctrl.set_peeking(&w, true, None);
                                                }
                                            }
                                        });
                                    }
                                }
                                return EventResult::PreventDefault;
                            }
                            winit::event::ElementState::Released => {
                                if local_space_down.replace(false) {
                                    if let Some(w) = weak.upgrade() {
                                        UI_REG.with(|cell| {
                                            if let Some(reg) = cell.borrow().as_ref() {
                                                if let Some((_, ctrl)) = &reg.overlay {
                                                    ctrl.set_peeking(&w, false, None);
                                                }
                                            }
                                        });
                                    }
                                }
                                return EventResult::PreventDefault;
                            }
                        }
                    }
                    winit::event::WindowEvent::Focused(focused) => {
                        cache_c.set_focused(WindowId::Overlay, *focused);
                        if !*focused {
                            #[cfg(target_os = "macos")]
                            if local_space_down.replace(false) {
                                if let Some(w) = weak.upgrade() {
                                    UI_REG.with(|cell| {
                                        if let Some(reg) = cell.borrow().as_ref() {
                                            if let Some((_, ctrl)) = &reg.overlay {
                                                ctrl.set_peeking(&w, false, None);
                                            }
                                        }
                                    });
                                }
                            }
                            #[cfg(target_os = "linux")]
                            if let Some(w) = weak.upgrade() {
                                if !w.get_external_space_peek() && w.get_space_peeking() {
                                    UI_REG.with(|cell| {
                                        if let Some(reg) = cell.borrow().as_ref() {
                                            if let Some((_, ctrl)) = &reg.overlay {
                                                ctrl.set_peeking(&w, false, None);
                                            }
                                        }
                                    });
                                }
                            }
                        }
                    }
                    winit::event::WindowEvent::MouseWheel { .. } => {
                        let has_popover = UI_REG.with(|cell| {
                            cell.borrow()
                                .as_ref()
                                .and_then(|reg| reg.overlay.as_ref())
                                .map(|(_, ctrl)| ctrl.has_revealed_popover())
                                .unwrap_or(false)
                        });
                        if ctx_c.state.config_snapshot().overlay_hide_on_scroll
                            && !ctx_c.state.overlay.pinned.load(Ordering::SeqCst)
                            && !has_popover
                        {
                            ctx_c.destroy_window(WindowId::Overlay);
                            return EventResult::PreventDefault;
                        }
                    }
                    winit::event::WindowEvent::MouseInput {
                        state: winit::event::ElementState::Pressed,
                        button,
                        ..
                    } => {
                        ctx_c.state.mark_internal_click("overlay");
                        if *button == winit::event::MouseButton::Right {
                            ctx_c.destroy_window(WindowId::Overlay);
                            return EventResult::PreventDefault;
                        }
                    }
                    winit::event::WindowEvent::Moved(_)
                    | winit::event::WindowEvent::Resized(_)
                    | winit::event::WindowEvent::ScaleFactorChanged { .. } => {
                        if let Some(w) = weak.upgrade() {
                            cache_c.set_outer_rect(
                                WindowId::Overlay,
                                read_window_outer_rect(w.window()),
                            );
                        }
                        if matches!(
                            ev,
                            winit::event::WindowEvent::Resized(_)
                                | winit::event::WindowEvent::ScaleFactorChanged { .. }
                        ) {
                            let _ = slint::invoke_from_event_loop(|| {
                                UI_REG.with(|cell| {
                                    if let Some(reg) = cell.borrow().as_ref() {
                                        if let Some((w, ctrl)) = &reg.overlay {
                                            ctrl.invalidate_region_cache();
                                            ctrl.refit_blocks(w);
                                        }
                                    }
                                });
                            });
                        }
                    }
                    _ => {}
                }
                EventResult::Propagate
            });
        }
        self.overlay = Some((win, ctrl));
    }

    fn ensure_settings(&mut self) {
        if self.settings.is_some() {
            return;
        }
        let Ok(win) = SettingsWindow::new() else { return };
        let cfg = self.ctx.state.config_snapshot();
        let g = win.global::<Theme>();
        g.set_dark(resolve_dark(&cfg));
        g.set_font_size(cfg.font_size as f32);
        g.set_font_family(platform_default_font().into());
        let ctrl = SettingsController::attach(&win, Arc::clone(&self.ctx));
        {
            win.window().on_close_requested(move || {
                hoverdict_core::controller::set_hotkey_recording(false);
                let _ = slint::invoke_from_event_loop(|| {
                    UI_REG.with(|cell| {
                        if let Some(reg) = cell.borrow_mut().as_mut() {
                            reg.destroy_window_now(WindowId::Settings);
                        }
                    });
                });
                CloseRequestResponse::KeepWindowShown
            });
        }
        {
            let ctx_c = Arc::clone(&self.ctx);
            let cache_c = Arc::clone(&self.cache);
            #[cfg(target_os = "macos")]
            let mac_mods = std::cell::Cell::new(winit::keyboard::ModifiersState::empty());
            let pending_mod = std::cell::Cell::new(None::<&'static str>);
            let mod_contaminated = std::cell::Cell::new(false);
            let dpi_state = std::cell::Cell::new((780.0f64, 560.0f64, 0.0f64));
            let dpi_guard_until = std::cell::Cell::new(None::<std::time::Instant>);
            let dpi_gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let chrome_applied = std::cell::Cell::new(false);
            let weak = win.as_weak();
            win.window().on_winit_window_event(move |ww, ev| {
                if !chrome_applied.replace(true) {
                    apply_native_win_icon(ww);
                    apply_window_titlebar_theme(ww, resolve_dark(&ctx_c.state.config_snapshot()));
                }
                match ev {
                    winit::event::WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                        let new_sf = (*scale_factor).max(0.5);
                        let (mut lw, mut lh, old_sf) = dpi_state.get();
                        if old_sf <= 0.1 {
                            let sz = ww.size();
                            let prev_sf = (ww.scale_factor() as f64).max(0.5);
                            lw = (sz.width as f64 / prev_sf).clamp(640.0, 1920.0);
                            lh = (sz.height as f64 / prev_sf).clamp(460.0, 1200.0);
                        }
                        dpi_state.set((lw, lh, new_sf));
                        dpi_guard_until
                            .set(Some(std::time::Instant::now() + Duration::from_millis(450)));
                        let tw = (lw * new_sf).round().clamp(640.0 * new_sf, 3840.0) as u32;
                        let th = (lh * new_sf).round().clamp(460.0 * new_sf, 2160.0) as u32;
                        apply_dpi_inner_size(&weak, tw, th);
                        let g_now = dpi_gen.fetch_add(1, Ordering::SeqCst) + 1;
                        let dpi_gen_c = Arc::clone(&dpi_gen);
                        let weak_dpi = weak.clone();
                        hoverdict_core::runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(60)).await;
                            if dpi_gen_c.load(Ordering::SeqCst) != g_now {
                                return;
                            }
                            let _ = slint::invoke_from_event_loop(move || {
                                if dpi_gen_c.load(Ordering::SeqCst) == g_now {
                                    apply_dpi_inner_size(&weak_dpi, tw, th);
                                }
                            });
                        });
                    }
                    winit::event::WindowEvent::Resized(new_sz) => {
                        let in_dpi_guard = dpi_guard_until
                            .get()
                            .map(|t| std::time::Instant::now() < t)
                            .unwrap_or(false);
                        if !in_dpi_guard
                            && !ww.is_minimized()
                            && new_sz.width > 0
                            && new_sz.height > 0
                        {
                            let cur_sf = (ww.scale_factor() as f64).max(0.5);
                            let (_, _, last_sf) = dpi_state.get();
                            if last_sf <= 0.1 || (cur_sf - last_sf).abs() < 0.01 {
                                dpi_state.set((
                                    (new_sz.width as f64 / cur_sf).clamp(640.0, 1920.0),
                                    (new_sz.height as f64 / cur_sf).clamp(460.0, 1200.0),
                                    cur_sf,
                                ));
                            }
                        }
                    }
                    winit::event::WindowEvent::Focused(focused) => {
                        cache_c.set_focused(WindowId::Settings, *focused);
                        if !*focused {
                            #[cfg(target_os = "macos")]
                            mac_mods.set(winit::keyboard::ModifiersState::empty());
                            pending_mod.set(None);
                            mod_contaminated.set(false);
                            hoverdict_core::controller::set_hotkey_recording(false);
                            if let Some(w) = weak.upgrade() {
                                if w.get_recording_hk_idx() >= 0 {
                                    w.set_recording_hk_idx(-1);
                                }
                            }
                        }
                    }
                    winit::event::WindowEvent::KeyboardInput { event, .. } => {
                        #[cfg(target_os = "macos")]
                        if event.state == winit::event::ElementState::Pressed {
                            if let (Some(w), Some(key)) = (weak.upgrade(), mac_recording_key(event.physical_key)) {
                                let idx = w.get_recording_hk_idx();
                                if idx >= 0 {
                                    pending_mod.set(None);
                                    mod_contaminated.set(true);
                                    let m = mac_mods.get();
                                    // Match the Slint callback's Command/Control convention.
                                    w.invoke_hotkey_key_captured(idx, key.into(), m.super_key(),
                                        m.alt_key(), m.shift_key(), m.control_key());
                                    return EventResult::PreventDefault;
                                }
                            }
                        }
                        let recording_sel = weak
                            .upgrade()
                            .map(|w| w.get_recording_hk_idx() == 1)
                            .unwrap_or(false);
                        let mod_key_name = match &event.logical_key {
                            winit::keyboard::Key::Named(winit::keyboard::NamedKey::Control) => {
                                Some("Ctrl")
                            }
                            winit::keyboard::Key::Named(winit::keyboard::NamedKey::Alt)
                            | winit::keyboard::Key::Named(winit::keyboard::NamedKey::AltGraph) => {
                                Some("Alt")
                            }
                            winit::keyboard::Key::Named(winit::keyboard::NamedKey::Shift) => {
                                Some("Shift")
                            }
                            winit::keyboard::Key::Named(winit::keyboard::NamedKey::Super)
                            | winit::keyboard::Key::Named(winit::keyboard::NamedKey::Meta) => {
                                Some("Super")
                            }
                            _ => None,
                        };
                        if !recording_sel {
                            pending_mod.set(None);
                            mod_contaminated.set(false);
                        } else if let Some(name) = mod_key_name {
                            let mut bare_alt_captured = false;
                            match event.state {
                                winit::event::ElementState::Pressed => {
                                    if !event.repeat {
                                        if pending_mod.get().is_none() && !mod_contaminated.get() {
                                            pending_mod.set(Some(name));
                                        } else if pending_mod.get() != Some(name) {
                                            pending_mod.set(None);
                                            mod_contaminated.set(true);
                                        }
                                    }
                                }
                                winit::event::ElementState::Released => {
                                    if pending_mod.get() == Some(name) {
                                        pending_mod.set(None);
                                        if !mod_contaminated.get() {
                                            if name == "Alt" {
                                                bare_alt_captured = true;
                                            }
                                            let _ = slint::invoke_from_event_loop(move || {
                                                UI_REG.with(|cell| {
                                                    if let Some(reg) = cell.borrow().as_ref() {
                                                        if let Some((w, ctrl)) = &reg.settings {
                                                            ctrl.on_single_modifier_captured(
                                                                w, &reg.ctx, name,
                                                            );
                                                        }
                                                    }
                                                });
                                            });
                                        }
                                    }
                                }
                            }
                            // Only swallow a completed bare Alt tap on release so Windows'
                            // system menu bar cannot steal focus; keep Alt key-down propagating
                            // so Slint records Alt in multi-key combos like Ctrl+Alt+N.
                            if bare_alt_captured {
                                return EventResult::PreventDefault;
                            }
                        } else if event.state == winit::event::ElementState::Pressed {
                            // Non-modifier key pressed (combo like Ctrl+C): do not treat as single modifier tap.
                            pending_mod.set(None);
                            mod_contaminated.set(true);
                        }
                    }
                    winit::event::WindowEvent::ModifiersChanged(mods) => {
                        #[cfg(target_os = "macos")]
                        mac_mods.set(mods.state());
                        let recording_sel = weak
                            .upgrade()
                            .map(|w| w.get_recording_hk_idx() == 1)
                            .unwrap_or(false);
                        if !recording_sel {
                            pending_mod.set(None);
                            mod_contaminated.set(false);
                        } else {
                            let st = mods.state();
                            let count = u8::from(st.control_key())
                                + u8::from(st.alt_key())
                                + u8::from(st.shift_key())
                                + u8::from(st.super_key());
                            if count == 1 && !mod_contaminated.get() {
                                let name = if st.control_key() {
                                    "Ctrl"
                                } else if st.alt_key() {
                                    "Alt"
                                } else if st.shift_key() {
                                    "Shift"
                                } else {
                                    "Super"
                                };
                                if pending_mod.get().is_none() {
                                    pending_mod.set(Some(name));
                                } else if pending_mod.get() != Some(name) {
                                    pending_mod.set(None);
                                    mod_contaminated.set(true);
                                }
                            } else if count == 0 {
                                let was_clean = !mod_contaminated.replace(false);
                                if let Some(name) = pending_mod.take() {
                                    if was_clean {
                                        let _ = slint::invoke_from_event_loop(move || {
                                            UI_REG.with(|cell| {
                                                if let Some(reg) = cell.borrow().as_ref() {
                                                    if let Some((w, ctrl)) = &reg.settings {
                                                        ctrl.on_single_modifier_captured(
                                                            w, &reg.ctx, name,
                                                        );
                                                    }
                                                }
                                            });
                                        });
                                    }
                                }
                            } else if count > 1 {
                                pending_mod.set(None);
                                mod_contaminated.set(true);
                            }
                        }
                    }
                    _ => {}
                }
                EventResult::Propagate
            });
        }
        self.settings = Some((win, ctrl));
    }

    fn show_managed(&mut self, id: WindowId, cursor_opt: Option<(i32, i32, i32, i32)>) {
        match id {
            WindowId::Mini => {
                self.ensure_mini();
                self.cache.bump_mini_show_gen();
                let saved = {
                    self.ctx.state.mini.mark_shown();
                    self.ctx.state.mini.mark_geom_changed();
                    self.ctx
                        .state
                        .config_snapshot()
                        .window_geometry
                        .get(MINI_GEOMETRY)
                        .copied()
                };
                if let Some((win, ctrl)) = &self.mini {
                    let dark = resolve_dark(&self.ctx.state.config_snapshot());
                    #[cfg(target_os = "macos")]
                    {
                        crate::win_native::configure_macos_mini_window(win.window());
                    }
                    ctrl.sync_on_show(win, &self.ctx);
                    let _ = win.show();
                    apply_native_win_icon(win.window());
                    apply_window_titlebar_theme(win.window(), dark);
                    let mons = read_available_monitors(win.window());
                    self.cache.set_monitors(mons.clone());
                    if let Some((cx, cy, sw, sh)) = cursor_opt {
                        let (w, h) = if let Some([_, _, sw_saved, sh_saved]) = saved {
                            #[cfg(target_os = "macos")]
                            let sf = 1.0f64;
                            #[cfg(not(target_os = "macos"))]
                            let sf = monitor_scale_at(self.ctx.ui.as_ref(), cx, cy).max(0.5);
                            let lw = ((sw_saved as f64) / sf).round().clamp(280.0, 1200.0) as i32;
                            let lh = ((sh_saved as f64) / sf).round().clamp(190.0, 900.0) as i32;
                            (lw, lh)
                        } else {
                            (360i32, 230i32)
                        };
                        let (px, py) =
                            place_avoiding_cursor(self.ctx.ui.as_ref(), cx, cy, w, h, sw, sh);
                        #[cfg(target_os = "macos")]
                        set_window_pos_and_size_phys(
                            win.window(),
                            px,
                            py,
                            Some(w as u32),
                            Some(h as u32),
                        );
                        #[cfg(not(target_os = "macos"))]
                        {
                            let sf = monitor_scale_at(self.ctx.ui.as_ref(), px, py);
                            let pw = (w as f64 * sf).round() as u32;
                            let ph = (h as f64 * sf).round() as u32;
                            set_window_pos_and_size_phys(win.window(), px, py, Some(pw), Some(ph));
                        }
                    } else if let Some(geom) = saved {
                        let (x, y, cw, ch) = resolve_saved_geometry(&mons, geom);
                        set_window_pos_and_size_phys(win.window(), x, y, Some(cw), Some(ch));
                    }
                    let _ = win.window().with_winit_window(|ww| {
                        ww.set_minimized(false);
                    });
                    force_activate_overlay(win.window());
                    win.window().request_redraw();
                    self.cache.set_visible(WindowId::Mini, true);
                    self.cache.set_minimized(WindowId::Mini, false);
                    self.cache.set_focused(WindowId::Mini, true);
                    self.cache
                        .set_outer_rect(WindowId::Mini, read_window_outer_rect(win.window()));
                }
            }
            WindowId::Settings => {
                self.ensure_settings();
                if let Some((win, _)) = &self.settings {
                    let dark = resolve_dark(&self.ctx.state.config_snapshot());
                    #[cfg(target_os = "macos")]
                    {
                        crate::win_native::configure_macos_mini_window(win.window());
                    }
                    let _ = win.show();
                    apply_native_win_icon(win.window());
                    apply_window_titlebar_theme(win.window(), dark);
                    let _ = win.window().with_winit_window(|ww| {
                        ww.set_minimized(false);
                    });
                    force_activate_overlay(win.window());
                    win.window().request_redraw();
                    self.cache.set_visible(WindowId::Settings, true);
                    self.cache.set_minimized(WindowId::Settings, false);
                    self.cache.set_focused(WindowId::Settings, true);
                    self.cache
                        .set_outer_rect(WindowId::Settings, read_window_outer_rect(win.window()));
                }
            }
            _ => {}
        }
    }

    /// Schedule a single debounced background working-set trim once all windows are hidden
    /// and all background tasks have finished, waiting 2s so rapid re-shows cancel cleanly.
    fn schedule_idle_trim_if_quiet(&self) {
        let seq = self.ctx.state.note_activity();
        if self.cache.any_window_visible() || self.ctx.state.active_task_count() > 0 {
            return;
        }
        let state = Arc::clone(&self.ctx.state);
        let cache = Arc::clone(&self.cache);
        hoverdict_core::runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if state.activity_seq() != seq
                || cache.any_window_visible()
                || state.active_task_count() > 0
            {
                return;
            }
            if state.try_claim_idle_trim(Duration::from_secs(10)) {
                let _ = tokio::task::spawn_blocking(trim_process_working_set).await;
            }
        });
    }

    fn hide_mini_now(&mut self) {
        self.cache.bump_mini_show_gen();
        if let Some((win, mini)) = &self.mini {
            if !is_window_iconic(win.window()) {
                if let Some(geom) = read_window_inner_geom(win.window()) {
                    persist_window_geom(Arc::clone(&self.ctx.state), MINI_GEOMETRY, geom, true);
                }
            }
            mini.cancel_on_hide(win, &self.ctx);
            self.ctx.maybe_stop_tts();
            let _ = win.hide();
        }
        self.cache.set_visible(WindowId::Mini, false);
        self.cache.set_minimized(WindowId::Mini, false);
        self.schedule_idle_trim_if_quiet();
    }

    fn hide_window_now(&mut self, id: WindowId) {
        match id {
            WindowId::Mini => self.hide_mini_now(),
            WindowId::Pop => {
                self.pop_show_gen = self.pop_show_gen.wrapping_add(1);
                if let Some((win, _)) = &self.pop {
                    #[cfg(target_os = "macos")]
                    crate::win_native::hide_macos_window_immediately(win.window());
                    let _ = win.hide();
                }
                self.cache.set_visible(WindowId::Pop, false);
                self.schedule_idle_trim_if_quiet();
            }
            WindowId::Hover => {
                self.hover_show_gen = self.hover_show_gen.saturating_add(1);
                self.ctx.state.hover.editing.store(false, Ordering::SeqCst);
                if let Some((win, ctrl)) = &self.hover {
                    #[cfg(target_os = "macos")]
                    crate::win_native::hide_macos_window_immediately(win.window());
                    let _ = win.hide();
                    ctrl.reset_pointer(&self.ctx);
                    ctrl.clear_hidden_models(win);
                }
                self.cache.set_visible(WindowId::Hover, false);
                self.schedule_idle_trim_if_quiet();
            }
            WindowId::Overlay => {
                self.destroy_window_now(WindowId::Overlay);
            }
            WindowId::Settings => {
                self.destroy_window_now(WindowId::Settings);
            }
        }
    }

    fn destroy_window_now(&mut self, id: WindowId) {
        match id {
            WindowId::Pop => {
                self.pop_show_gen = self.pop_show_gen.wrapping_add(1);
                if let Some((win, _)) = self.pop.take() {
                    #[cfg(target_os = "macos")]
                    crate::win_native::hide_macos_window_immediately(win.window());
                    let _ = win.hide();
                }
                self.cache.set_visible(WindowId::Pop, false);
                self.schedule_idle_trim_if_quiet();
            }
            WindowId::Hover => {
                self.hover_show_gen = self.hover_show_gen.saturating_add(1);
                self.hover_target_pos = None;
                self.ctx.state.hover.editing.store(false, Ordering::SeqCst);
                if let Some((win, ctrl)) = self.hover.take() {
                    #[cfg(target_os = "macos")]
                    crate::win_native::hide_macos_window_immediately(win.window());
                    let _ = win.hide();
                    ctrl.reset_pointer(&self.ctx);
                    ctrl.clear_hidden_models(&win);
                }
                self.cache.set_visible(WindowId::Hover, false);
                self.schedule_idle_trim_if_quiet();
            }
            WindowId::Overlay => {
                self.overlay_target_rect = None;
                self.ctx.state.overlay.seq.fetch_add(1, Ordering::SeqCst);
                if let Some((win, _)) = self.overlay.take() {
                    #[cfg(target_os = "macos")]
                    crate::win_native::hide_macos_window_immediately(win.window());
                    let _ = win.hide();
                }
                self.cache.set_visible(WindowId::Overlay, false);
                self.schedule_idle_trim_if_quiet();
            }
            WindowId::Settings => {
                if let Some((win, ctrl)) = &self.settings {
                    ctrl.finish_save(win, &self.ctx, || {
                        UI_REG.with(|cell| {
                            if let Some(reg) = cell.borrow_mut().as_mut() {
                                if let Some((win, _)) = reg.settings.take() {
                                    let _ = win.hide();
                                }
                                reg.cache.set_visible(WindowId::Settings, false);
                                reg.schedule_idle_trim_if_quiet();
                            }
                        });
                    });
                }
            }
            WindowId::Mini => self.hide_mini_now(),
        }
    }

    #[cfg(target_os = "linux")]
    fn close_snip_windows(&mut self) {
        for win in self.snips.drain(..) {
            let _ = win.hide();
        }
    }

    fn show_popup_at_now(&mut self, id: WindowId, px: i32, py: i32) {
        match id {
            WindowId::Pop => {
                self.ensure_pop();
                self.pop_show_gen = self.pop_show_gen.wrapping_add(1);
                let pop_gen = self.pop_show_gen;
                if let Some((win, _)) = &self.pop {
                    #[cfg(target_os = "macos")]
                    let (pw, ph) = (36, 36);
                    #[cfg(not(target_os = "macos"))]
                    let (pw, ph) = {
                        let sf = monitor_scale_at(self.ctx.ui.as_ref(), px, py);
                        ((36.0 * sf).round() as i32, (36.0 * sf).round() as i32)
                    };

                    #[cfg(target_os = "macos")]
                    {
                        win.window()
                            .set_position(slint::LogicalPosition::new(px as f32, py as f32));
                        win.window()
                            .set_size(slint::LogicalSize::new(pw as f32, ph as f32));
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        win.window()
                            .set_position(slint::PhysicalPosition::new(px, py));
                        win.window()
                            .set_size(slint::PhysicalSize::new(pw.max(16) as u32, ph.max(16) as u32));
                    }

                    self.cache.set_visible(WindowId::Pop, true);

                    // On Windows & macOS, Slint creates the winit window asynchronously on the
                    // next event-loop tick. Await it first so native styles, positioning, and
                    // rounded clip region apply reliably on first show without flashing or clipping.
                    #[cfg(any(target_os = "windows", target_os = "macos"))]
                    if !crate::win_native::has_winit_window(win.window()) {
                        let weak = win.as_weak();
                        let _ = slint::spawn_local(async move {
                            let Some(w) = weak.upgrade() else { return };
                            let _ = w.window().winit_window().await;
                            UI_REG.with(|cell| {
                                let guard = cell.borrow();
                                let Some(reg) = guard.as_ref() else { return };
                                if reg.pop_show_gen != pop_gen
                                    || !reg.cache.is_visible(WindowId::Pop)
                                {
                                    return;
                                }
                                configure_popup_window(w.window(), false);
                                position_popup_window(w.window(), px, py, pw, ph, false, false);
                                apply_rounded_region_phys(w.window(), pw, ph, 9.0, 2.0);
                                #[cfg(target_os = "macos")]
                                crate::win_native::set_macos_window_alpha(w.window(), 1.0);
                                let _ = w.show();
                                configure_popup_window(w.window(), false);
                                position_popup_window(w.window(), px, py, pw, ph, false, true);
                                apply_rounded_region_phys(w.window(), pw, ph, 9.0, 2.0);
                                #[cfg(target_os = "macos")]
                                {
                                    crate::win_native::set_macos_window_alpha(w.window(), 1.0);
                                    crate::win_native::order_front_macos_regardless(w.window());
                                }
                                reg.cache.set_outer_rect(
                                    WindowId::Pop,
                                    read_window_outer_rect(w.window()),
                                );
                            });
                        });
                        return;
                    }

                    let _ = pop_gen;
                    configure_popup_window(win.window(), false);
                    position_popup_window(win.window(), px, py, pw, ph, false, false);
                    apply_rounded_region_phys(win.window(), pw, ph, 9.0, 2.0);
                    #[cfg(target_os = "macos")]
                    crate::win_native::set_macos_window_alpha(win.window(), 1.0);
                    let _ = win.show();
                    configure_popup_window(win.window(), false);
                    position_popup_window(win.window(), px, py, pw, ph, false, true);
                    apply_rounded_region_phys(win.window(), pw, ph, 9.0, 2.0);
                    #[cfg(target_os = "macos")]
                    {
                        crate::win_native::set_macos_window_alpha(win.window(), 1.0);
                        crate::win_native::order_front_macos_regardless(win.window());
                    }
                    self.cache
                        .set_outer_rect(WindowId::Pop, read_window_outer_rect(win.window()));
                }
            }
            WindowId::Hover => {
                self.ensure_hover();
                self.hover_target_pos = Some((px, py));
                self.hover_show_gen = self.hover_show_gen.saturating_add(1);
                let show_gen = self.hover_show_gen;
                if let Some((win, _)) = &self.hover {
                    let init_h_log = (win.get_desired_height().round() as i32).clamp(44, 380);
                    #[cfg(target_os = "macos")]
                    let (pw, ph) = (320, init_h_log);
                    #[cfg(not(target_os = "macos"))]
                    let (pw, ph) = {
                        let sf = monitor_scale_at(self.ctx.ui.as_ref(), px, py);
                        (
                            (320.0 * sf).round() as i32,
                            (init_h_log as f64 * sf).round() as i32,
                        )
                    };

                    #[cfg(target_os = "macos")]
                    {
                        win.window()
                            .set_position(slint::LogicalPosition::new(px as f32, py as f32));
                        win.window()
                            .set_size(slint::LogicalSize::new(pw as f32, ph as f32));
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        win.window()
                            .set_position(slint::PhysicalPosition::new(px, py));
                        win.window()
                            .set_size(slint::PhysicalSize::new(pw.max(16) as u32, ph.max(16) as u32));
                    }

                    self.cache.set_visible(WindowId::Hover, true);

                    #[cfg(target_os = "windows")]
                    if !crate::win_native::has_winit_window(win.window()) {
                        let weak = win.as_weak();
                        let _ = slint::spawn_local(async move {
                            let Some(w) = weak.upgrade() else { return };
                            let _ = w.window().winit_window().await;
                            UI_REG.with(|cell| {
                                let guard = cell.borrow();
                                let Some(reg) = guard.as_ref() else { return };
                                if reg.hover_show_gen != show_gen
                                    || !reg.cache.is_visible(WindowId::Hover)
                                {
                                    return;
                                }
                                if reg.cache.monitors.lock().map(|g| g.is_empty()).unwrap_or(true) {
                                    let mons = read_available_monitors(w.window());
                                    if !mons.is_empty() {
                                        reg.cache.set_monitors(mons);
                                    }
                                }
                                let (tx, ty) = reg.hover_target_pos.unwrap_or((px, py));
                                let cur_h_log =
                                    (w.get_desired_height().round() as i32).clamp(44, 380);
                                let sf = monitor_scale_at(reg.ctx.ui.as_ref(), tx, ty);
                                let rw = (320.0 * sf).round() as i32;
                                let rh = (cur_h_log as f64 * sf).round() as i32;
                                configure_popup_window(w.window(), false);
                                position_popup_window(w.window(), tx, ty, rw, rh, false, false);
                                apply_rounded_region_phys(w.window(), rw, rh, 12.0, 2.0);
                                let _ = w.show();
                                let actual = read_window_outer_rect(w.window());
                                hoverdict_core::core::log::info(
                                    "ui",
                                    &format!(
                                        "hover first-show ready backend={} target=({tx},{ty},{rw},{rh}) actual={actual:?}",
                                        crate::win_native::describe_window_backend(w.window())
                                    ),
                                );
                                reg.cache.set_outer_rect(WindowId::Hover, actual);
                            });
                        });
                        return;
                    }

                    configure_popup_window(win.window(), false);
                    position_popup_window(win.window(), px, py, pw, ph, false, false);
                    apply_rounded_region_phys(win.window(), pw, ph, 12.0, 2.0);
                    #[cfg(target_os = "macos")]
                    crate::win_native::set_macos_window_alpha(win.window(), 1.0);
                    let _ = win.show();
                    if self.cache.monitors.lock().map(|g| g.is_empty()).unwrap_or(true) {
                        let mons = read_available_monitors(win.window());
                        if !mons.is_empty() {
                            self.cache.set_monitors(mons);
                        }
                    }
                    position_popup_window(win.window(), px, py, pw, ph, false, true);
                    apply_rounded_region_phys(win.window(), pw, ph, 12.0, 2.0);
                    #[cfg(target_os = "macos")]
                    {
                        crate::win_native::set_macos_window_alpha(win.window(), 1.0);
                        crate::win_native::order_front_macos_regardless(win.window());
                    }
                    let actual = read_window_outer_rect(win.window());
                    hoverdict_core::core::log::info(
                        "ui",
                        &format!(
                            "hover show backend={} target=({px},{py},{pw},{ph}) actual={actual:?}",
                            crate::win_native::describe_window_backend(win.window())
                        ),
                    );
                    self.cache.set_outer_rect(WindowId::Hover, actual);
                    #[cfg(target_os = "macos")]
                    watch_hover_pointer(show_gen);

                    // Guard against WM placement overrides (e.g. GNOME Mutter placing newly
                    // mapped XWayland windows at top-left ~15-35ms after XMapWindow) and
                    // mixed-DPI WM_DPICHANGED repositioning.
                    for delay_ms in [35u64, 90u64] {
                        hoverdict_core::runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            let _ = slint::invoke_from_event_loop(move || {
                                UI_REG.with(|cell| {
                                    if let Some(reg) = cell.borrow().as_ref() {
                                        if reg.hover_show_gen != show_gen
                                            || !reg.cache.is_visible(WindowId::Hover)
                                        {
                                            return;
                                        }
                                        let (tx, ty) = reg.hover_target_pos.unwrap_or((px, py));
                                        if let Some((w, _)) = &reg.hover {
                                            let cur_h_log =
                                                (w.get_desired_height().round() as i32)
                                                    .clamp(44, 380);
                                            #[cfg(target_os = "macos")]
                                            let (rw, rh) = (320, cur_h_log);
                                            #[cfg(not(target_os = "macos"))]
                                            let (rw, rh) = {
                                                let sf = monitor_scale_at(
                                                    reg.ctx.ui.as_ref(),
                                                    tx,
                                                    ty,
                                                );
                                                (
                                                    (320.0 * sf).round() as i32,
                                                    (cur_h_log as f64 * sf).round() as i32,
                                                )
                                            };
                                            let drifted = read_window_outer_rect(w.window())
                                                .map(|(ax, ay, aw, ah, _)| {
                                                    (ax - tx).abs() > 2
                                                        || (ay - ty).abs() > 2
                                                        || (aw - rw).abs() > 2
                                                        || (ah - rh).abs() > 2
                                                })
                                                .unwrap_or(true);
                                            if drifted {
                                                configure_popup_window(w.window(), false);
                                                position_popup_window(
                                                    w.window(),
                                                    tx,
                                                    ty,
                                                    rw,
                                                    rh,
                                                    false,
                                                    false,
                                                );
                                                apply_rounded_region_phys(
                                                    w.window(),
                                                    rw,
                                                    rh,
                                                    12.0,
                                                    2.0,
                                                );
                                                reg.cache.set_outer_rect(
                                                    WindowId::Hover,
                                                    read_window_outer_rect(w.window()),
                                                );
                                            }
                                        }
                                    }
                                });
                            });
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn show_overlay_now(&mut self, win_x: i32, win_y: i32, win_w: i32, win_h: i32) {
        self.ensure_overlay();
        self.overlay_target_rect = Some((win_x, win_y, win_w, win_h));
        let ov_seq = self.ctx.state.overlay.seq.load(Ordering::SeqCst);
        if let Some((win, ctrl)) = &self.overlay {
            // Seed target position & size before show() so the window maps directly at the
            // requested rect instead of flashing at default 320x120 / (0,0).
            #[cfg(target_os = "macos")]
            {
                win.window()
                    .set_position(slint::LogicalPosition::new(win_x as f32, win_y as f32));
                win.window().set_size(slint::LogicalSize::new(
                    win_w.max(16) as f32,
                    win_h.max(16) as f32,
                ));
            }
            #[cfg(not(target_os = "macos"))]
            {
                win.window()
                    .set_position(slint::PhysicalPosition::new(win_x, win_y));
                win.window().set_size(slint::PhysicalSize::new(
                    win_w.max(16) as u32,
                    win_h.max(16) as u32,
                ));
            }
            self.cache.set_visible(WindowId::Overlay, true);

            #[cfg(target_os = "windows")]
            if !crate::win_native::has_winit_window(win.window()) {
                let weak = win.as_weak();
                let ctx_first = Arc::clone(&self.ctx);
                let _ = slint::spawn_local(async move {
                    let Some(w) = weak.upgrade() else { return };
                    let _ = w.window().winit_window().await;
                    let mut should_check_drift = false;
                    UI_REG.with(|cell| {
                        let guard = cell.borrow();
                        let Some(reg) = guard.as_ref() else { return };
                        if reg.ctx.state.overlay.seq.load(Ordering::SeqCst) != ov_seq
                            || !reg.cache.is_visible(WindowId::Overlay)
                        {
                            return;
                        }
                        if reg.cache.monitors.lock().map(|g| g.is_empty()).unwrap_or(true) {
                            let mons = read_available_monitors(w.window());
                            if !mons.is_empty() {
                                reg.cache.set_monitors(mons);
                            }
                        }
                        configure_popup_window(w.window(), true);
                        position_popup_window(w.window(), win_x, win_y, win_w, win_h, false, false);
                        if let Some((_, ctrl)) = &reg.overlay {
                            ctrl.invalidate_region_cache();
                            ctrl.sync_region(&w);
                        }
                        let _ = w.show();
                        position_popup_window(w.window(), win_x, win_y, win_w, win_h, true, true);
                        if let Some((_, ctrl)) = &reg.overlay {
                            ctrl.sync_region(&w);
                        }
                        force_activate_overlay(w.window());
                        w.invoke_focus_root();
                        let actual = read_window_outer_rect(w.window());
                        hoverdict_core::core::log::info(
                            "ui",
                            &format!(
                                "overlay first-show ready backend={} target=({win_x},{win_y},{win_w},{win_h}) actual={actual:?}",
                                crate::win_native::describe_window_backend(w.window())
                            ),
                        );
                        reg.cache.set_focused(WindowId::Overlay, true);
                        reg.cache.set_outer_rect(WindowId::Overlay, actual);
                        should_check_drift = true;
                    });
                    if should_check_drift {
                        hoverdict_core::runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(30)).await;
                            if ctx_first.state.overlay.seq.load(Ordering::SeqCst) != ov_seq {
                                return;
                            }
                            let _ = slint::invoke_from_event_loop(move || {
                                UI_REG.with(|cell| {
                                    if let Some(reg) = cell.borrow().as_ref() {
                                        if reg.ctx.state.overlay.seq.load(Ordering::SeqCst) != ov_seq
                                            || !reg.cache.is_visible(WindowId::Overlay)
                                        {
                                            return;
                                        }
                                        if let Some((w, ctrl)) = &reg.overlay {
                                            let drifted = read_window_outer_rect(w.window())
                                                .map(|(ax, ay, aw, ah, _)| {
                                                    (ax - win_x).abs() > 2
                                                        || (ay - win_y).abs() > 2
                                                        || (aw - win_w).abs() > 2
                                                        || (ah - win_h).abs() > 2
                                                })
                                                .unwrap_or(true);
                                            if drifted {
                                                configure_popup_window(w.window(), true);
                                                position_popup_window(
                                                    w.window(),
                                                    win_x,
                                                    win_y,
                                                    win_w,
                                                    win_h,
                                                    false,
                                                    false,
                                                );
                                                ctrl.invalidate_region_cache();
                                                ctrl.refit_blocks(w);
                                                reg.cache.set_outer_rect(
                                                    WindowId::Overlay,
                                                    read_window_outer_rect(w.window()),
                                                );
                                            }
                                        }
                                    }
                                });
                            });
                        });
                    }
                });
                return;
            }

            configure_popup_window(win.window(), true);
            position_popup_window(win.window(), win_x, win_y, win_w, win_h, false, false);
            ctrl.invalidate_region_cache();
            ctrl.sync_region(win);
            let _ = win.show();
            if self.cache.monitors.lock().map(|g| g.is_empty()).unwrap_or(true) {
                let mons = read_available_monitors(win.window());
                if !mons.is_empty() {
                    self.cache.set_monitors(mons);
                }
            }
            position_popup_window(win.window(), win_x, win_y, win_w, win_h, true, true);
            ctrl.sync_region(win);
            #[cfg(target_os = "macos")]
            {
                let alpha = if ctrl.is_macos_peeking() { 0.0 } else { 1.0 };
                crate::win_native::set_macos_window_alpha(win.window(), alpha);
                crate::win_native::order_front_macos_regardless(win.window());
            }
            force_activate_overlay(win.window());
            win.invoke_focus_root();
            let actual = read_window_outer_rect(win.window());
            hoverdict_core::core::log::info(
                "ui",
                &format!(
                    "overlay show backend={} target=({win_x},{win_y},{win_w},{win_h}) actual={actual:?}",
                    crate::win_native::describe_window_backend(win.window())
                ),
            );
            self.cache.set_focused(WindowId::Overlay, true);
            self.cache.set_outer_rect(WindowId::Overlay, actual);

            // Re-assert exact geometry after 30ms ONLY if the WM/DPI shifted the window;
            // never unconditionally re-activate focus if the user already clicked away.
            let ctx_c = Arc::clone(&self.ctx);
            hoverdict_core::runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                if ctx_c.state.overlay.seq.load(Ordering::SeqCst) != ov_seq {
                    return;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    UI_REG.with(|cell| {
                        if let Some(reg) = cell.borrow().as_ref() {
                            if reg.ctx.state.overlay.seq.load(Ordering::SeqCst) != ov_seq
                                || !reg.cache.is_visible(WindowId::Overlay)
                            {
                                return;
                            }
                            if let Some((w, ctrl)) = &reg.overlay {
                                let drifted = read_window_outer_rect(w.window())
                                    .map(|(ax, ay, aw, ah, _)| {
                                        (ax - win_x).abs() > 2
                                            || (ay - win_y).abs() > 2
                                            || (aw - win_w).abs() > 2
                                            || (ah - win_h).abs() > 2
                                    })
                                    .unwrap_or(true);
                                if drifted {
                                    configure_popup_window(w.window(), true);
                                    position_popup_window(
                                        w.window(),
                                        win_x,
                                        win_y,
                                        win_w,
                                        win_h,
                                        false,
                                        false,
                                    );
                                    ctrl.invalidate_region_cache();
                                    ctrl.refit_blocks(w);
                                    reg.cache.set_outer_rect(
                                        WindowId::Overlay,
                                        read_window_outer_rect(w.window()),
                                    );
                                }
                            }
                        }
                    });
                });
            });
        }
    }

    fn ensure_toast(&mut self) {
        if self.toast.is_some() {
            return;
        }
        let Ok(win) = ToastWindow::new() else { return };
        let cfg = self.ctx.state.config_snapshot();
        let g = win.global::<Theme>();
        g.set_dark(resolve_dark(&cfg));
        g.set_font_size(cfg.font_size as f32);
        g.set_font_family(platform_default_font().into());
        win.set_opaque_card(cfg!(target_os = "macos"));
        let native_configured = std::cell::Cell::new(false);
        win.window().on_winit_window_event(move |ww, _| {
            if !native_configured.replace(true) {
                configure_toast_window(ww);
            }
            EventResult::Propagate
        });
        self.toast = Some(win);
    }

    fn show_toast_now(&mut self, message: String, active: bool) {
        self.ensure_toast();
        self.toast_gen = self.toast_gen.wrapping_add(1);
        let gen = self.toast_gen;

        let units: f64 = message
            .chars()
            .map(|c| if c.is_ascii() { 0.62 } else { 1.05 })
            .sum();
        let log_w = (units * 13.0 + 48.0).ceil().clamp(160.0, 420.0);
        let log_h = 36.0;

        let mons = self.ctx.ui.available_monitors();
        let cursor = probe_exact_cursor();
        let target_mon = cursor
            .and_then(|(cx, cy, _, _)| hoverdict_core::geometry::pick_monitor_rect(&mons, cx, cy))
            .or_else(|| mons.iter().find(|m| m.is_primary).copied())
            .or_else(|| mons.first().copied());

        let (px, py, pw, ph) = if let Some(m) = target_mon {
            let cs = hoverdict_core::geometry::platform_coord_scale(m.scale);
            let pw = (log_w * cs).round() as i32;
            let ph = (log_h * cs).round() as i32;
            let px = m.work_x + (m.work_w - pw) / 2;
            let py = (m.work_y + m.work_h - ph - (56.0 * cs).round() as i32).max(m.work_y + 16);
            (px, py, pw, ph)
        } else {
            let pw = log_w.round() as i32;
            let ph = log_h.round() as i32;
            (600, 720, pw, ph)
        };

        if let Some(win) = &self.toast {
            win.set_message(message.into());
            win.set_active(active);
            #[cfg(target_os = "macos")]
            {
                win.window()
                    .set_position(slint::LogicalPosition::new(px as f32, py as f32));
                win.window()
                    .set_size(slint::LogicalSize::new(pw as f32, ph as f32));
            }
            #[cfg(not(target_os = "macos"))]
            {
                win.window()
                    .set_position(slint::PhysicalPosition::new(px, py));
                win.window()
                    .set_size(slint::PhysicalSize::new(pw.max(16) as u32, ph.max(16) as u32));
            }

            #[cfg(target_os = "windows")]
            let deferred = if !crate::win_native::has_winit_window(win.window()) {
                let weak = win.as_weak();
                let _ = slint::spawn_local(async move {
                    let Some(w) = weak.upgrade() else { return };
                    let _ = w.window().winit_window().await;
                    UI_REG.with(|cell| {
                        let guard = cell.borrow();
                        let Some(reg) = guard.as_ref() else { return };
                        if reg.toast_gen != gen {
                            return;
                        }
                        configure_toast_window(w.window());
                        position_popup_window(w.window(), px, py, pw, ph, false, false);
                        apply_rounded_region_phys(w.window(), pw, ph, 16.0, 2.0);
                        let _ = w.show();
                    });
                });
                true
            } else {
                false
            };
            #[cfg(not(target_os = "windows"))]
            let deferred = false;

            if !deferred {
                configure_toast_window(win.window());
                position_popup_window(win.window(), px, py, pw, ph, false, false);
                apply_rounded_region_phys(win.window(), pw, ph, 16.0, 2.0);
                #[cfg(target_os = "macos")]
                crate::win_native::set_macos_window_alpha(win.window(), 1.0);
                let _ = win.show();
                position_popup_window(win.window(), px, py, pw, ph, false, true);
                apply_rounded_region_phys(win.window(), pw, ph, 16.0, 2.0);
                #[cfg(target_os = "macos")]
                {
                    crate::win_native::set_macos_window_alpha(win.window(), 1.0);
                    crate::win_native::order_front_macos_regardless(win.window());
                }
            }
        }

        slint::Timer::single_shot(Duration::from_millis(1350), move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow().as_ref() {
                    if reg.toast_gen == gen {
                        if let Some(w) = &reg.toast {
                            let _ = w.hide();
                        }
                    }
                }
            });
        });
    }

    fn handle_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::ThemeChanged(info) => self.apply_theme(&info),
            UiEvent::ConfigChanged => {
                if let Some((win, ctrl)) = &self.settings {
                    ctrl.sync_external_hover_config(win, &self.ctx);
                }
            }
            UiEvent::ShowToast { message, active } => self.show_toast_now(message, active),
            UiEvent::TranslateResult(res) => {
                if let Some((win, ctrl)) = &self.mini {
                    ctrl.on_translate_result(win, &self.ctx, res);
                }
            }
            UiEvent::SetMiniQuery(text) => {
                self.ensure_mini();
                if let Some((win, ctrl)) = &self.mini {
                    ctrl.set_query(win, &self.ctx, text);
                }
            }
            UiEvent::PopShow => {
                if let Some((_, ctrl)) = &self.pop {
                    ctrl.on_pop_show(&self.ctx);
                }
            }
            UiEvent::HoverState { seq, payload } => {
                if seq != self.ctx.state.hover.seq.load(Ordering::SeqCst) {
                    return;
                }
                self.ensure_hover();
                if let Some((win, ctrl)) = &self.hover {
                    ctrl.apply_state(win, &self.ctx, payload);
                }
            }
            UiEvent::HoverRelease => {
                if let Some((_, ctrl)) = &self.hover {
                    ctrl.on_hover_release(&self.ctx);
                }
            }
            UiEvent::OverlayState(payload) => {
                if payload.seq != self.ctx.state.overlay.seq.load(Ordering::SeqCst) {
                    return;
                }
                self.ensure_overlay();
                if let Some((win, ctrl)) = &self.overlay {
                    ctrl.apply_state(win, payload);
                }
            }
            UiEvent::OverlayBlockUpdate(upd) => {
                if let Some((win, ctrl)) = &self.overlay {
                    ctrl.apply_block_update(win, upd);
                }
            }
            UiEvent::OverlayPeek(peeking) => {
                if let Some((win, ctrl)) = &self.overlay {
                    ctrl.set_peeking(win, peeking, self.overlay_target_rect);
                }
            }
            UiEvent::VocabUpdated => {
                if let Some((win, ctrl)) = &self.mini {
                    ctrl.refresh_star(win);
                }
                if let Some((win, ctrl)) = &self.hover {
                    ctrl.refresh_star(win);
                }
                if let Some((win, ctrl)) = &self.settings {
                    ctrl.refresh_vocab(win);
                }
            }
            UiEvent::HistoryCleared => {
                if let Some((win, ctrl)) = &self.mini {
                    ctrl.forget_history(win);
                }
                if let Some((win, ctrl)) = &self.settings {
                    ctrl.refresh_history(win);
                }
            }
            UiEvent::HistoryUpdated => {
                if let Some((win, ctrl)) = &self.settings {
                    ctrl.refresh_history(win);
                }
            }
        }
    }
}

impl UiHost for SlintHost {
    fn show_managed_window(&self, id: WindowId) {
        if let Some(ctx) = self.ctx_slot.get().and_then(std::sync::Weak::upgrade) {
            ctx.state.note_activity();
        }
        if id == WindowId::Mini {
            self.cache.bump_mini_show_gen();
        }
        let cursor_opt = if id == WindowId::Mini {
            if let Some(ctx) = self.ctx_slot.get().and_then(std::sync::Weak::upgrade) {
                ctx.state.mark_internal_click("mini");
                if ctx.state.config_snapshot().mini_follow_cursor {
                    probe_exact_cursor()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let _ = slint::invoke_from_event_loop(move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    reg.show_managed(id, cursor_opt);
                }
            });
        });
    }

    fn hide_window(&self, id: WindowId) {
        self.cache.set_visible(id, false);
        let _ = slint::invoke_from_event_loop(move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    reg.hide_window_now(id);
                }
            });
        });
    }

    fn hide_mini(&self) {
        let expected_gen = self.cache.mini_show_gen();
        self.cache.set_visible(WindowId::Mini, false);
        let _ = slint::invoke_from_event_loop(move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    if reg.cache.mini_show_gen() == expected_gen {
                        reg.hide_mini_now();
                    }
                }
            });
        });
    }

    fn toggle_mini(&self) {
        let visible = self.is_window_visible(WindowId::Mini)
            && !self.cache.is_minimized(WindowId::Mini);
        if visible {
            if let Some(ctx) = self.ctx_slot.get().and_then(std::sync::Weak::upgrade) {
                if ctx.state.mini.shown_age() < Duration::from_millis(450) {
                    return;
                }
            }
            self.hide_mini();
        } else {
            self.show_managed_window(WindowId::Mini);
        }
    }

    fn destroy_window(&self, id: WindowId) {
        self.cache.set_visible(id, false);
        let _ = slint::invoke_from_event_loop(move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    reg.destroy_window_now(id);
                }
            });
        });
    }

    fn is_window_visible(&self, id: WindowId) -> bool {
        self.cache.is_visible(id)
    }

    fn is_window_focused(&self, id: WindowId) -> bool {
        self.cache
            .snaps
            .lock()
            .ok()
            .and_then(|m| m.get(&id).map(|s| s.focused))
            .unwrap_or(false)
    }

    fn is_window_minimized(&self, id: WindowId) -> bool {
        self.cache.is_minimized(id)
    }

    fn window_outer_rect(&self, id: WindowId) -> Option<(i32, i32, i32, i32, f64)> {
        self.cache
            .snaps
            .lock()
            .ok()
            .and_then(|m| m.get(&id).and_then(|s| s.outer_rect))
    }

    fn show_popup_at(&self, id: WindowId, px: i32, py: i32) {
        let expected_hover = if id == WindowId::Hover {
            let tok = self.cache.bump_hover_show_token();
            self.ctx_slot
                .get()
                .and_then(std::sync::Weak::upgrade)
                .map(|ctx| (ctx.state.hover.seq.load(Ordering::SeqCst), tok))
        } else {
            None
        };
        if let Some(ctx) = self.ctx_slot.get().and_then(std::sync::Weak::upgrade) {
            ctx.state.note_activity();
            ctx.state.mark_internal_click(id.as_label());
        }
        self.cache.set_visible(id, true);
        let _ = slint::invoke_from_event_loop(move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    if let Some((exp_seq, exp_tok)) = expected_hover {
                        if reg.ctx.state.hover.seq.load(Ordering::SeqCst) != exp_seq {
                            if reg.cache.hover_show_token() == exp_tok {
                                reg.cache.set_visible(WindowId::Hover, false);
                            }
                            return;
                        }
                    }
                    reg.show_popup_at_now(id, px, py);
                }
            });
        });
    }

    fn show_overlay_rect(&self, rx: i32, ry: i32, rw: i32, rh: i32) -> OverlayLayout {
        if let Some(ctx) = self.ctx_slot.get().and_then(std::sync::Weak::upgrade) {
            ctx.state.note_activity();
            ctx.state.mark_internal_click("overlay");
        }
        let mons = self.available_monitors();
        let (win_x, win_y, win_w, win_h, layout) = compute_overlay_layout(&mons, rx, ry, rw, rh);
        self.cache.set_visible(WindowId::Overlay, true);
        let _ = slint::invoke_from_event_loop(move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    reg.show_overlay_now(win_x, win_y, win_w, win_h);
                }
            });
        });
        layout
    }

    fn resize_hover_height(&self, logical_h: u32) {
        let clamped = logical_h.clamp(44, 380);
        let _ = slint::invoke_from_event_loop(move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    if !reg.cache.is_visible(WindowId::Hover) {
                        return;
                    }
                    let anchor = reg.hover_target_pos;
                    if let Some((win, _)) = &reg.hover {
                        let outer = read_window_outer_rect(win.window());
                        let anchor_xy = anchor.or_else(|| outer.map(|(x, y, _, _, _)| (x, y)));
                        if let Some((wx, wy)) = anchor_xy {
                            let ww = outer.map(|(_, _, w, _, _)| w).unwrap_or(320);
                            let sf_fallback = outer.map(|(_, _, _, _, s)| s).unwrap_or(1.0);
                            let mons = reg.ctx.ui.available_monitors();
                            let (cs, target_y) = if let Some(m) =
                                hoverdict_core::geometry::pick_monitor_rect(&mons, wx + ww / 2, wy)
                            {
                                let cs = hoverdict_core::geometry::platform_coord_scale(m.scale);
                                let target_h = (clamped as f64 * cs).round() as i32;
                                let margin = (8.0 * cs).round() as i32;
                                let max_y = (m.work_y + m.work_h - target_h - margin)
                                    .max(m.work_y + margin);
                                (cs, wy.min(max_y))
                            } else {
                                (
                                    hoverdict_core::geometry::platform_coord_scale(sf_fallback),
                                    wy,
                                )
                            };
                            let target_w = (320.0 * cs).round() as i32;
                            let target_h = (clamped as f64 * cs).round() as i32;
                            reg.hover_target_pos = Some((wx, target_y));
                            let same_geom = outer.is_some_and(|(ox, oy, ow, oh, _)| {
                                (ox - wx).abs() <= 1
                                    && (oy - target_y).abs() <= 1
                                    && (ow - target_w).abs() <= 1
                                    && (oh - target_h).abs() <= 1
                            });
                            if !same_geom {
                                position_popup_window(
                                    win.window(),
                                    wx,
                                    target_y,
                                    target_w,
                                    target_h,
                                    false,
                                    false,
                                );
                                apply_rounded_region_phys(
                                    win.window(),
                                    target_w,
                                    target_h,
                                    12.0,
                                    2.0,
                                );
                            }
                        } else {
                            set_window_logical_size(win.window(), 320.0, clamped as f64);
                            apply_rounded_region(win.window(), 12.0, 2.0);
                        }
                        reg.cache
                            .set_outer_rect(WindowId::Hover, read_window_outer_rect(win.window()));
                    }
                }
            });
        });
    }

    #[cfg(target_os = "linux")]
    fn open_snip_windows(
        &self,
        session_id: u64,
        frames: Vec<Arc<image::RgbImage>>,
        geoms: Vec<hoverdict_core::state::SnipGeom>,
    ) -> usize {
        let count = frames.len().min(geoms.len());
        if count == 0 {
            return 0;
        }
        let queued = slint::invoke_from_event_loop(move || {
            let ctx_opt = UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    reg.close_snip_windows();
                    Some(Arc::clone(&reg.ctx))
                } else {
                    None
                }
            });
            let Some(ctx) = ctx_opt else {
                return;
            };
            let snips = crate::snip::create_snip_windows(&ctx, session_id, frames, geoms);
            if snips.is_empty() {
                hoverdict_core::controller::fail_snip_open(&ctx, session_id);
                return;
            }
            let stored = UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    reg.snips = snips;
                    true
                } else {
                    false
                }
            });
            if !stored {
                hoverdict_core::controller::fail_snip_open(&ctx, session_id);
            }
        });
        if queued.is_err() {
            0
        } else {
            count
        }
    }

    #[cfg(target_os = "linux")]
    fn destroy_snip_windows(&self) {
        let _ = slint::invoke_from_event_loop(|| {
            hide_all_snip_windows_now();
        });
    }

    fn available_monitors(&self) -> Vec<MonitorRect> {
        // Refresh on demand, including after waking or hot-plugging. This runs
        // on worker threads too, so never wait for the AppKit event loop here.
        #[cfg(target_os = "macos")]
        if let Ok(mut last) = self.cache.last_display_probe.lock() {
            if last.as_ref().is_none_or(|stamp| stamp.elapsed() >= Duration::from_secs(1)) {
                let monitors = enumerate_monitors_os();
                if !monitors.is_empty() {
                    self.cache.set_monitors(monitors);
                    *last = Some(std::time::Instant::now());
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            let os_mons = enumerate_monitors_os();
            if !os_mons.is_empty() {
                return os_mons;
            }
        }
        let cached = self
            .cache
            .monitors
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        if !cached.is_empty() {
            return cached;
        }
        enumerate_monitors_os()
    }

    fn emit(&self, event: UiEvent) {
        if let UiEvent::TranslateResult(res) = event {
            if self.pending_results.enqueue(res) {
                let pending = Arc::clone(&self.pending_results);
                let _ = slint::invoke_from_event_loop(move || {
                    let batch = pending.drain();
                    if batch.is_empty() {
                        return;
                    }
                    UI_REG.with(|cell| {
                        if let Some(reg) = cell.borrow_mut().as_mut() {
                            for res in batch {
                                reg.handle_event(UiEvent::TranslateResult(res));
                            }
                        }
                    });
                });
            }
            return;
        }
        if let UiEvent::OverlayBlockUpdate(upd) = event {
            if self.pending_overlay_updates.enqueue(upd) {
                let pending = Arc::clone(&self.pending_overlay_updates);
                let _ = slint::invoke_from_event_loop(move || {
                    let batch = pending.drain();
                    if batch.is_empty() {
                        return;
                    }
                    UI_REG.with(|cell| {
                        if let Some(reg) = cell.borrow_mut().as_mut() {
                            if let Some((win, ctrl)) = &reg.overlay {
                                ctrl.apply_block_updates(win, batch);
                            }
                        }
                    });
                });
            }
            return;
        }
        let _ = slint::invoke_from_event_loop(move || {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    reg.handle_event(event);
                }
            });
        });
    }

    fn quit(&self) {
        let _ = slint::invoke_from_event_loop(|| {
            UI_REG.with(|cell| {
                if let Some(reg) = cell.borrow_mut().as_mut() {
                    if let Some((win, ctrl)) = &reg.settings {
                        ctrl.finish_save(win, &reg.ctx, || { let _ = slint::quit_event_loop(); });
                        return;
                    }
                }
                let _ = slint::quit_event_loop();
            });
        });
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn hide_all_snip_windows_now() {
    UI_REG.with(|cell| {
        if let Ok(mut borrow) = cell.try_borrow_mut() {
            if let Some(reg) = borrow.as_mut() {
                reg.close_snip_windows();
            }
        }
    });
}

#[cfg(test)]
mod hover_edit_tests {
    use super::{is_small_click_movement, PendingOverlayUpdates, PendingTranslateResults};
    use hoverdict_core::services::empty_result;
    use hoverdict_core::ui_host::OverlayBlockUpdate;

    #[test]
    fn small_click_movement_allows_minor_jitter_and_rejects_drag() {
        assert!(is_small_click_movement(Some((10.0, 10.0)), Some((13.0, 14.0))));
        assert!(is_small_click_movement(Some((10.0, 10.0)), Some((16.0, 10.0))));
        assert!(!is_small_click_movement(Some((10.0, 10.0)), Some((17.0, 10.0))));
        assert!(is_small_click_movement(None, Some((10.0, 10.0))));
    }

    #[test]
    fn translate_result_coalescer_prefers_latest_and_preserves_final() {
        let q = PendingTranslateResults::new();
        let mut p1 = empty_result("openai", "hello", "zh-CN");
        p1.query_id = 1;
        p1.attempt_id = 1;
        p1.is_streaming = true;
        p1.translated_text = "hel".into();
        assert!(q.enqueue(p1));

        let mut p2 = empty_result("openai", "hello", "zh-CN");
        p2.query_id = 1;
        p2.attempt_id = 1;
        p2.is_streaming = true;
        p2.translated_text = "hello".into();
        assert!(!q.enqueue(p2));

        let mut fin = empty_result("openai", "hello", "zh-CN");
        fin.query_id = 1;
        fin.attempt_id = 1;
        fin.is_finished = true;
        fin.translated_text = "hello world".into();
        assert!(!q.enqueue(fin));

        // Stale streaming frame for same attempt must not clobber finished result
        let mut late = empty_result("openai", "hello", "zh-CN");
        late.query_id = 1;
        late.attempt_id = 1;
        late.is_streaming = true;
        late.translated_text = "hello wor".into();
        assert!(!q.enqueue(late));

        let batch = q.drain();
        assert_eq!(batch.len(), 1);
        assert!(batch[0].is_finished);
        assert_eq!(batch[0].translated_text, "hello world");
    }

    #[test]
    fn overlay_update_coalescer_drops_stale_seq_and_deduplicates_idx() {
        let q = PendingOverlayUpdates::new();
        assert!(q.enqueue(OverlayBlockUpdate {
            seq: 1,
            idx: 0,
            text: "old".into(),
            error: None,
        }));
        // Newer seq supersedes seq 1
        assert!(!q.enqueue(OverlayBlockUpdate {
            seq: 2,
            idx: 0,
            text: "first".into(),
            error: None,
        }));
        // Stale seq 1 is ignored
        assert!(!q.enqueue(OverlayBlockUpdate {
            seq: 1,
            idx: 1,
            text: "stale".into(),
            error: None,
        }));
        // Same idx in seq 2 replaces previous value
        assert!(!q.enqueue(OverlayBlockUpdate {
            seq: 2,
            idx: 0,
            text: "updated".into(),
            error: None,
        }));
        assert!(!q.enqueue(OverlayBlockUpdate {
            seq: 2,
            idx: 1,
            text: "second".into(),
            error: None,
        }));
        let batch = q.drain();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].seq, 2);
        assert_eq!(batch[0].idx, 0);
        assert_eq!(batch[0].text, "updated");
        assert_eq!(batch[1].idx, 1);
        assert_eq!(batch[1].text, "second");
    }
}
