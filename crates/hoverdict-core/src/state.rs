//! Application-wide shared state and concurrency invariants.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::core::cache::PENDING_SELECTION_TTL;
use crate::core::config::AppConfig;
use crate::core::sync::LockExt;
use crate::platform::hotkeys::ListenerConfig;
use crate::platform::screencast::SilentCapturer;
use crate::services::ServiceEngine;

pub const MAX_SELECTION_CHARS: usize = 8000;
/// Upper bound for raw selection text passed into MiniWindow so the UI can display
/// an accurate original character count when truncating to `MAX_SELECTION_CHARS`.
pub const MAX_RAW_SELECTION_CHARS: usize = 100_000;

static PROCESS_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
const EPOCH_BIAS_MS: u64 = 60_000;

fn now_monotonic_ms() -> u64 {
    EPOCH_BIAS_MS.saturating_add(PROCESS_EPOCH.elapsed().as_millis() as u64)
}

fn elapsed_since_ms(recorded_ms: u64) -> Duration {
    Duration::from_millis(now_monotonic_ms().saturating_sub(recorded_ms))
}

pub enum PendingSelection {
    None,
    Ready {
        gesture_id: u64,
        text: String,
        at: Instant,
        rect: Option<[i32; 4]>,
    },
}

impl PendingSelection {
    pub fn is_expired(&self) -> bool {
        match self {
            Self::None => false,
            Self::Ready { at, .. } => at.elapsed() >= PENDING_SELECTION_TTL,
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SnipOutcome {
    Selected(usize, [f64; 4]),
    Cancelled,
    OpenFailed,
}

#[cfg(target_os = "linux")]
pub type SnipReplyTx = tokio::sync::oneshot::Sender<SnipOutcome>;

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug)]
pub struct SnipGeom {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub has_cursor: bool,
}

/// State owned by the main translation window (`mini`) and its active translation queries.
pub struct MiniState {
    pub pinned: AtomicBool,
    shown_at_ms: AtomicU64,
    geom_at_ms: AtomicU64,
    pub geom_save_scheduled: AtomicBool,
    pub geom_save_deadline: Mutex<Option<Instant>>,
    pub query_seq: AtomicU64,
    attempt_seq: AtomicU64,
    active_query_tasks: Mutex<HashMap<String, (u64, tokio::task::JoinHandle<()>)>>,
}

impl MiniState {
    pub fn new() -> Self {
        Self {
            pinned: AtomicBool::new(false),
            shown_at_ms: AtomicU64::new(0),
            geom_at_ms: AtomicU64::new(0),
            geom_save_scheduled: AtomicBool::new(false),
            geom_save_deadline: Mutex::new(None),
            query_seq: AtomicU64::new(0),
            attempt_seq: AtomicU64::new(0),
            active_query_tasks: Mutex::new(HashMap::new()),
        }
    }

    pub fn next_attempt_id(&self) -> u64 {
        self.attempt_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn mark_shown(&self) {
        self.shown_at_ms.store(now_monotonic_ms(), Ordering::Relaxed);
    }

    pub fn mark_geom_changed(&self) {
        self.geom_at_ms.store(now_monotonic_ms(), Ordering::Relaxed);
    }

    pub fn shown_age(&self) -> Duration {
        elapsed_since_ms(self.shown_at_ms.load(Ordering::Relaxed))
    }

    pub fn geom_age(&self) -> Duration {
        elapsed_since_ms(self.geom_at_ms.load(Ordering::Relaxed))
    }

    pub fn abort_query_tasks(&self) {
        let tasks = {
            let mut guard = self.active_query_tasks.lock_safe();
            std::mem::take(&mut *guard)
        };
        for (_, (_, h)) in tasks {
            h.abort();
        }
    }

    /// Replace the active translation task for a single `service_id`, aborting only
    /// that card's previous in-flight task while leaving all other service cards untouched.
    /// If `query_id` is already stale when inserting, the new handle is aborted immediately.
    pub fn replace_service_task(
        &self,
        query_id: u64,
        attempt_id: u64,
        service_id: String,
        handle: tokio::task::JoinHandle<()>,
    ) {
        let mut guard = self.active_query_tasks.lock_safe();
        if self.query_seq.load(Ordering::SeqCst) != query_id {
            drop(guard);
            handle.abort();
            return;
        }
        let prev = guard.insert(service_id, (attempt_id, handle));
        drop(guard);
        if let Some((_, old)) = prev {
            old.abort();
        }
    }

    /// Remove a finished task handle only if its `attempt_id` is still the active one.
    pub fn finish_service_task(&self, service_id: &str, attempt_id: u64) {
        let mut guard = self.active_query_tasks.lock_safe();
        if guard
            .get(service_id)
            .is_some_and(|(active_attempt, _)| *active_attempt == attempt_id)
        {
            guard.remove(service_id);
        }
    }
}

impl Default for MiniState {
    fn default() -> Self {
        Self::new()
    }
}

/// Previous hover lookup settings remembered when toggling modifier-free hover mode via hotkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverFreeRestore {
    pub enable_hover_lookup: bool,
    pub modifier: String,
}

/// State owned by the hover OCR lookup card (`hover`).
pub struct HoverState {
    pub seq: AtomicU64,
    pub card_hovered: AtomicBool,
    pub editing: AtomicBool,
    free_restore: Mutex<Option<HoverFreeRestore>>,
}

impl HoverState {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            card_hovered: AtomicBool::new(false),
            editing: AtomicBool::new(false),
            free_restore: Mutex::new(None),
        }
    }

    pub fn reset(&self) {
        self.card_hovered.store(false, Ordering::SeqCst);
        self.editing.store(false, Ordering::SeqCst);
    }

    /// Synchronously invalidate any in-flight hover OCR/lookup and clear hover UI flags.
    pub fn cancel(&self) -> u64 {
        let next = self.seq.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        self.reset();
        next
    }

    /// Conditionally invalidate only if `seq` still matches `expected` (avoids cancelling a newer card).
    pub fn cancel_if_seq(&self, expected: u64) -> bool {
        let next = expected.wrapping_add(1);
        if self
            .seq
            .compare_exchange(expected, next, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.reset();
            true
        } else {
            false
        }
    }

    pub fn save_free_restore(&self, enable_hover_lookup: bool, modifier: String) {
        *self.free_restore.lock_safe() = Some(HoverFreeRestore {
            enable_hover_lookup,
            modifier,
        });
    }

    pub fn take_free_restore(&self) -> Option<HoverFreeRestore> {
        self.free_restore.lock_safe().take()
    }

    pub fn clear_free_restore(&self) {
        *self.free_restore.lock_safe() = None;
    }
}

impl Default for HoverState {
    fn default() -> Self {
        Self::new()
    }
}

/// State owned by the in-place translation overlay (`overlay`).
pub struct OverlayState {
    pub seq: AtomicU64,
    pub pinned: AtomicBool,
    pub has_popover: AtomicBool,
    last_ocr_rect: Mutex<Option<[i32; 4]>>,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            pinned: AtomicBool::new(false),
            has_popover: AtomicBool::new(false),
            last_ocr_rect: Mutex::new(None),
        }
    }

    pub fn set_last_ocr_rect(&self, rect: Option<[i32; 4]>) {
        *self.last_ocr_rect.lock_safe() = rect;
    }

    pub fn last_ocr_rect(&self) -> Option<[i32; 4]> {
        *self.last_ocr_rect.lock_safe()
    }

    pub fn reset(&self) {
        self.seq.fetch_add(1, Ordering::SeqCst);
        self.pinned.store(false, Ordering::SeqCst);
        self.has_popover.store(false, Ordering::SeqCst);
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct TraySelectionSnapshot {
    pub at: Instant,
    pub gesture_id: u64,
    /// External window identifier `(hwnd_or_xwin, pid)` on Windows/Linux, or `(0, pid)` on macOS.
    pub target: Option<(isize, u32)>,
    /// Validated pending selection snapshot captured before the tray click stole focus.
    pub cached_text: Option<(String, Option<[i32; 4]>)>,
    pub source_app: Option<String>,
}

struct SelectionInner {
    source_app: Option<String>,
    pending: PendingSelection,
    last_primary_text: String,
    last_consumed_rect: Option<[i32; 4]>,
    last_consumed_at: Instant,
    last_consumed_gesture_id: u64,
    last_drag_span: Option<([i32; 4], Instant)>,
    #[cfg(not(target_os = "macos"))]
    gesture_window: Option<(u64, isize, u32)>,
    #[cfg(target_os = "macos")]
    gesture_pid: Option<(u64, u32)>,
    #[cfg(target_os = "linux")]
    probed_text: String,
    #[cfg(not(target_os = "linux"))]
    last_gesture_anchor: Option<((i32, i32), Instant)>,
    last_gesture_at: Instant,
    tray_snapshot: Option<TraySelectionSnapshot>,
    tray_menu_armed_at: Option<Instant>,
}

fn rect_moved_significantly(prev: Option<[i32; 4]>, next: Option<[i32; 4]>) -> bool {
    match (prev, next) {
        (Some([ax, ay, aw, ah]), Some([bx, by, bw, bh])) => {
            let acx = ax + aw / 2;
            let acy = ay + ah / 2;
            let bcx = bx + bw / 2;
            let bcy = by + bh / 2;
            (acx - bcx).abs() >= 16 || (acy - bcy).abs() >= 16
        }
        (None, Some(_)) => true,
        _ => false,
    }
}

pub struct SelectionState {
    gesture_seq: AtomicU64,
    inflight_gen: AtomicU64,
    probe_notify: tokio::sync::Notify,
    inner: Mutex<SelectionInner>,
}

impl SelectionState {
    pub fn new() -> Self {
        Self {
            gesture_seq: AtomicU64::new(0),
            inflight_gen: AtomicU64::new(0),
            probe_notify: tokio::sync::Notify::new(),
            inner: Mutex::new(SelectionInner {
                source_app: None,
                pending: PendingSelection::None,
                last_primary_text: String::new(),
                last_consumed_rect: None,
                last_consumed_at: Instant::now() - Duration::from_secs(60),
                last_consumed_gesture_id: 0,
                last_drag_span: None,
                #[cfg(not(target_os = "macos"))]
                gesture_window: None,
                #[cfg(target_os = "macos")]
                gesture_pid: None,
                #[cfg(target_os = "linux")]
                probed_text: String::new(),
                #[cfg(not(target_os = "linux"))]
                last_gesture_anchor: None,
                last_gesture_at: Instant::now() - Duration::from_secs(60),
                tray_snapshot: None,
                tray_menu_armed_at: None,
            }),
        }
    }

    /// Start a new selection gesture, returning its monotonic generation ID and invalidating
    /// any pending selection from an earlier gesture.
    pub fn begin_gesture(&self) -> u64 {
        let id = self.gesture_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut guard = self.inner.lock_safe();
        guard.last_gesture_at = Instant::now();
        guard.pending = PendingSelection::None;
        guard.source_app = None;
        guard.tray_snapshot = None;
        guard.tray_menu_armed_at = None;
        id
    }

    #[cfg(target_os = "macos")]
    pub fn bind_macos_pid(&self, id: u64, pid: u32) {
        let mut g = self.inner.lock_safe();
        if id != self.current_gesture_id() {
            return;
        }
        if pid == 0 || g.gesture_pid.map(|(_, p)| p) != Some(pid) {
            g.last_consumed_rect = None;
            g.last_gesture_anchor = None;
        }
        g.gesture_pid = (pid != 0).then_some((id, pid));
        g.last_drag_span = None;
    }

    /// Lightweight pre-menu capture invoked on tray icon mouse-down before the OS menu
    /// steals foreground focus. Never performs blocking AX/UIA calls.
    pub fn begin_tray_interaction(&self, target: Option<(isize, u32)>, max_pending_age: Duration) {
        let now = Instant::now();
        let gesture_id = self.current_gesture_id();
        let mut g = self.inner.lock_safe();
        g.tray_menu_armed_at = Some(now);

        let pending_fresh = match &g.pending {
            PendingSelection::Ready {
                gesture_id: pgid,
                text,
                at,
                rect,
            } if *pgid == gesture_id && at.elapsed() <= max_pending_age && !text.is_empty() => {
                Some((text.clone(), *rect))
            }
            _ => None,
        };

        // If the OS taskbar/tray overflow panel already stole focus before Down (common on
        // Windows when clicking `^` or the taskbar before right-clicking HoverDict), recover
        // the last verified external target even when there is no cached mouse-drag selection
        // (e.g. keyboard selection or drag whose passive probe returned empty).
        #[cfg(not(target_os = "macos"))]
        let effective_target = target
            .or_else(|| {
                g.gesture_window
                    .filter(|(gid, _, _)| *gid == gesture_id)
                    .map(|(_, win, pid)| (win, pid))
            })
            .or_else(|| {
                crate::platform::selection::last_external_foreground(Duration::from_secs(120))
            });
        #[cfg(target_os = "macos")]
        let effective_target = target
            .or_else(|| {
                g.gesture_pid
                    .filter(|(gid, _)| *gid == gesture_id)
                    .map(|(_, pid)| (0, pid))
            })
            .or_else(|| {
                crate::platform::selection::last_external_foreground(Duration::from_secs(120))
            });

        let cached_matches_target = match (effective_target, &pending_fresh) {
            (Some((win, pid)), Some(_)) => {
                #[cfg(not(target_os = "macos"))]
                {
                    g.gesture_window == Some((gesture_id, win, pid))
                }
                #[cfg(target_os = "macos")]
                {
                    let _ = win;
                    g.gesture_pid == Some((gesture_id, pid))
                }
            }
            _ => false,
        };

        g.tray_snapshot = effective_target.map(|tgt| TraySelectionSnapshot {
            at: now,
            gesture_id,
            target: Some(tgt),
            cached_text: if cached_matches_target {
                pending_fresh
            } else {
                None
            },
            source_app: if cached_matches_target {
                g.source_app.clone()
            } else {
                None
            },
        });
    }

    pub fn is_tray_interaction_recent(&self, max_age: Duration) -> bool {
        self.inner
            .lock_safe()
            .tray_menu_armed_at
            .is_some_and(|at| at.elapsed() <= max_age)
    }

    pub fn peek_tray_target(&self, max_age: Duration) -> Option<(isize, u32)> {
        let g = self.inner.lock_safe();
        let snap = g.tray_snapshot.as_ref()?;
        if snap.at.elapsed() > max_age {
            return None;
        }
        snap.target
    }

    pub fn take_tray_snapshot(
        &self,
        max_age: Duration,
        blacklist: &[String],
    ) -> Option<TraySelectionSnapshot> {
        let mut g = self.inner.lock_safe();
        g.tray_menu_armed_at = None;
        let snap = g.tray_snapshot.take()?;
        if snap.at.elapsed() > max_age {
            return None;
        }
        if crate::platform::selection_source_blocked(blacklist, snap.source_app.as_deref()) {
            return None;
        }
        Some(snap)
    }

    pub fn clear_tray_snapshot(&self) {
        let mut g = self.inner.lock_safe();
        g.tray_snapshot = None;
        g.tray_menu_armed_at = None;
    }

    pub fn set_source_app(&self, id: u64, app: Option<String>) {
        let mut g = self.inner.lock_safe();
        if self.current_gesture_id() == id { g.source_app = app; }
    }

    pub fn current_gesture_id(&self) -> u64 {
        self.gesture_seq.load(Ordering::SeqCst)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn bind_window(&self, id: u64, source: Option<(isize, u32)>) {
        let mut g = self.inner.lock_safe();
        if id != self.current_gesture_id() { return }
        if source.is_none() || g.gesture_window.map(|(_, win, pid)| (win, pid)) != source {
            g.last_consumed_rect = None;
        }
        g.gesture_window = source.map(|(win, pid)| (id, win, pid));
        g.last_drag_span = None;
        #[cfg(target_os = "windows")]
        { g.last_gesture_anchor = None; }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn prepare_shortcut(&self, id: u64, target: Option<(isize, u32)>) -> bool {
        let mut g = self.inner.lock_safe();
        if id != self.current_gesture_id() { return false }
        let mismatch = match (g.gesture_window, target) {
            // Desktop environments without foreground-window tracking (e.g. Ubuntu GNOME Wayland)
            // report `None` on both gesture and trigger; do not treat that as a cross-window switch.
            (None, None) => false,
            (Some((gid, gw, gp)), Some((tw, tp))) => gid != id || gw != tw || gp != tp,
            _ => true,
        };
        if mismatch {
            g.pending = PendingSelection::None;
            g.last_drag_span = None;
            g.last_consumed_rect = None;
            g.last_gesture_at = Instant::now() - Duration::from_secs(60);
            #[cfg(target_os = "windows")]
            { g.last_gesture_anchor = None; }
        }
        true
    }

    #[cfg(target_os = "linux")]
    pub fn foreign_primary(&self, id: u64, target: Option<(isize, u32)>, text: &str) -> bool {
        let g = self.inner.lock_safe();
        g.gesture_window.is_some()
            && g.gesture_window != target.map(|(win, pid)| (id, win, pid))
            && !text.is_empty()
            && text == g.probed_text
    }

    pub fn begin_probe(&self, gesture_id: u64) {
        self.inflight_gen.store(gesture_id, Ordering::SeqCst);
    }

    pub fn end_probe(&self, gesture_id: u64) {
        if self
            .inflight_gen
            .compare_exchange(gesture_id, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.probe_notify.notify_waiters();
        }
    }

    /// Wait up to `timeout` for any in-flight selection probe to finish.
    /// Returns false if a selection is still being resolved at the deadline.
    pub async fn wait_for_probe(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while self.inflight_gen.load(Ordering::SeqCst) != 0 {
            let notified = self.probe_notify.notified();
            // Re-check after registering the waiter so we never miss a wakeup.
            if self.inflight_gen.load(Ordering::SeqCst) == 0 {
                break;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                break;
            }
        }
        self.inflight_gen.load(Ordering::SeqCst) == 0
    }

    #[cfg(not(target_os = "linux"))]
    pub fn last_gesture_within(&self, window: Duration) -> bool {
        self.inner.lock_safe().last_gesture_at.elapsed() < window
    }

    pub fn record_drag_span(&self, span: [i32; 4]) {
        let mut g = self.inner.lock_safe();
        let now = Instant::now();
        g.last_drag_span = Some((span, now));
        g.last_gesture_at = now;
    }

    pub fn recent_drag_span(&self, max_age: Duration) -> Option<[i32; 4]> {
        self.inner
            .lock_safe()
            .last_drag_span
            .filter(|(_, at)| at.elapsed() < max_age)
            .map(|(span, _)| span)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn record_gesture_anchor(&self, pos: (i32, i32)) {
        self.inner.lock_safe().last_gesture_anchor = Some((pos, Instant::now()));
    }

    pub fn recent_gesture_anchor(&self, max_age: Duration) -> Option<(i32, i32)> {
        #[cfg(not(target_os = "linux"))]
        {
            self.inner
                .lock_safe()
                .last_gesture_anchor
                .filter(|(_, at)| at.elapsed() < max_age)
                .map(|(pos, _)| pos)
        }
        #[cfg(target_os = "linux")]
        {
            let _ = max_age;
            None
        }
    }

    pub fn recent_consumed_rect(&self, max_age: Duration) -> Option<[i32; 4]> {
        let guard = self.inner.lock_safe();
        if guard.last_consumed_at.elapsed() < max_age {
            guard.last_consumed_rect
        } else {
            None
        }
    }

    /// Commit a probed selection result bound to `gesture_id`.
    /// Returns `false` if a newer gesture has superseded `gesture_id` or if the text is a
    /// duplicate without new geometry evidence (e.g. stale PRIMARY at the same location).
    pub fn finish_probe_ready(
        &self,
        gesture_id: u64,
        text: String,
        rect: Option<[i32; 4]>,
        allow_same_position: bool,
    ) -> bool {
        if self.gesture_seq.load(Ordering::SeqCst) != gesture_id {
            return false;
        }
        let mut guard = self.inner.lock_safe();
        if self.gesture_seq.load(Ordering::SeqCst) != gesture_id {
            return false;
        }
        if !allow_same_position && guard.last_primary_text == text {
            let is_newer_gesture = gesture_id > guard.last_consumed_gesture_id;
            let moved = rect_moved_significantly(guard.last_consumed_rect, rect);
            if !(is_newer_gesture && moved) {
                return false;
            }
        }
        #[cfg(target_os = "linux")]
        { guard.probed_text = text.clone(); }
        guard.last_gesture_at = Instant::now();
        guard.pending = PendingSelection::Ready {
            gesture_id,
            text,
            at: Instant::now(),
            rect,
        };
        true
    }

    /// Clear pending selection ONLY if it belongs to `max_gesture_id` or an older gesture.
    /// Prevents delayed outside-click cleanups (85ms) from wiping a newer selection.
    pub fn clear_pending_for_gesture(&self, max_gesture_id: u64) {
        let mut guard = self.inner.lock_safe();
        let should_clear = matches!(
            guard.pending,
            PendingSelection::Ready { gesture_id, .. } if gesture_id <= max_gesture_id
        );
        if should_clear {
            let prev = std::mem::replace(&mut guard.pending, PendingSelection::None);
            #[cfg(target_os = "linux")]
            if let PendingSelection::Ready { text, .. } = prev {
                if !text.is_empty() {
                    guard.last_primary_text = text;
                }
                guard.last_gesture_at = Instant::now() - Duration::from_secs(60);
            }
            #[cfg(not(target_os = "linux"))]
            let _ = prev;
        }
    }

    pub fn purge_expired_pending(&self) {
        let mut guard = self.inner.lock_safe();
        if guard.pending.is_expired() {
            guard.pending = PendingSelection::None;
        }
    }

    pub fn take_pending_for_trigger(&self, max_age: Duration) -> Option<(String, Option<[i32; 4]>)> {
        self.take_permitted(max_age, &[])
    }

    pub fn take_permitted(&self, max_age: Duration, blacklist: &[String]) -> Option<(String, Option<[i32; 4]>)> {
        let mut guard = self.inner.lock_safe();
        if crate::platform::selection_source_blocked(blacklist, guard.source_app.as_deref()) {
            guard.pending = PendingSelection::None;
            return None;
        }
        let prev = std::mem::replace(&mut guard.pending, PendingSelection::None);
        match prev {
            PendingSelection::Ready {
                gesture_id,
                text,
                at,
                rect,
            } if at.elapsed() < max_age && !text.is_empty() => {
                #[cfg(not(target_os = "linux"))]
                guard.last_primary_text.clear();
                #[cfg(target_os = "linux")]
                {
                    guard.last_primary_text = text.clone();
                    guard.last_gesture_at = Instant::now() - Duration::from_secs(60);
                }
                guard.last_consumed_rect = rect;
                guard.last_consumed_at = Instant::now();
                guard.last_consumed_gesture_id = gesture_id;
                Some((text, rect))
            }
            _ => None,
        }
    }

    #[cfg(target_os = "linux")]
    pub fn last_primary_text(&self) -> String {
        self.inner.lock_safe().last_primary_text.clone()
    }

    pub fn set_last_primary_text(&self, text: String) {
        self.inner.lock_safe().last_primary_text = text;
    }

    #[cfg(target_os = "linux")]
    pub fn set_last_primary_if_empty(&self, text: String) {
        let mut guard = self.inner.lock_safe();
        if guard.last_primary_text.is_empty() {
            guard.last_primary_text = text;
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn clear_last_primary_text(&self) {
        self.inner.lock_safe().last_primary_text.clear();
    }

    pub fn accept_if_changed(&self, text: &str, allow_same: bool) -> bool {
        let mut guard = self.inner.lock_safe();
        if guard.last_primary_text == text && !allow_same {
            return false;
        }
        guard.last_primary_text = text.to_string();
        true
    }

    #[cfg(target_os = "linux")]
    pub fn accept_linux_hotkey_selection(&self, norm: &str, recent_window: Duration) -> bool {
        let mut guard = self.inner.lock_safe();
        let recent_gesture = guard.last_gesture_at.elapsed() < recent_window;
        if guard.last_primary_text == norm && !recent_gesture {
            return false;
        }
        guard.last_primary_text = norm.to_string();
        guard.last_gesture_at = Instant::now() - Duration::from_secs(60);
        true
    }
}

impl Default for SelectionState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "linux")]
struct SnipInner {
    next_session_id: u64,
    active_session_id: u64,
    tx: Option<SnipReplyTx>,
}

pub struct SnipState {
    pub ocr_seq: AtomicU64,
    pub ocr_capturing: AtomicBool,
    #[cfg(target_os = "linux")]
    inner: Mutex<SnipInner>,
}

impl SnipState {
    pub fn new() -> Self {
        Self {
            ocr_seq: AtomicU64::new(0),
            ocr_capturing: AtomicBool::new(false),
            #[cfg(target_os = "linux")]
            inner: Mutex::new(SnipInner {
                next_session_id: 0,
                active_session_id: 0,
                tx: None,
            }),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn begin_session(&self, tx: SnipReplyTx) -> u64 {
        let mut g = self.inner.lock_safe();
        g.next_session_id = g.next_session_id.saturating_add(1);
        let id = g.next_session_id;
        g.active_session_id = id;
        g.tx = Some(tx);
        id
    }

    #[cfg(target_os = "linux")]
    pub fn take_tx_for(&self, session_id: u64) -> Option<SnipReplyTx> {
        let mut g = self.inner.lock_safe();
        if g.active_session_id == session_id {
            g.tx.take()
        } else {
            None
        }
    }

    #[cfg(target_os = "linux")]
    pub fn cancel_session(&self, session_id: u64) {
        let mut g = self.inner.lock_safe();
        if g.active_session_id == session_id {
            g.tx = None;
        }
    }
}

impl Default for SnipState {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII guard tracking an active background user task (OCR, snip, hover lookup, screenshot copy)
/// so idle working-set cleanup never runs mid-task and always notices completed windowless tasks.
pub struct ActiveTaskGuard {
    state: Arc<AppState>,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        self.state.active_tasks.fetch_sub(1, Ordering::SeqCst);
        self.state.note_activity();
    }
}

pub struct AppState {
    config: RwLock<Arc<AppConfig>>,
    pub config_save_lock: tokio::sync::Mutex<()>,
    pub engine: Arc<ServiceEngine>,
    pub capturer: Arc<SilentCapturer>,
    listener_cfg: Arc<Mutex<ListenerConfig>>,
    pub mini: MiniState,
    pub hover: HoverState,
    pub overlay: OverlayState,
    pub selection: SelectionState,
    pub snip: SnipState,
    internal_clicks: Mutex<HashMap<String, Instant>>,
    just_updated_version: Mutex<Option<String>>,
    activity_seq: AtomicU64,
    active_tasks: std::sync::atomic::AtomicUsize,
    last_trimmed_activity_seq: AtomicU64,
    last_trim_at: Mutex<Option<Instant>>,
    pub exe_path: String,
}

impl AppState {
    pub fn new(
        cfg: AppConfig,
        engine: Arc<ServiceEngine>,
        capturer: Arc<SilentCapturer>,
        listener_cfg: Arc<Mutex<ListenerConfig>>,
        just_updated_version: Option<String>,
        exe_path: String,
    ) -> Self {
        Self {
            config: RwLock::new(Arc::new(cfg)),
            config_save_lock: tokio::sync::Mutex::new(()),
            engine,
            capturer,
            listener_cfg,
            mini: MiniState::new(),
            hover: HoverState::new(),
            overlay: OverlayState::new(),
            selection: SelectionState::new(),
            snip: SnipState::new(),
            internal_clicks: Mutex::new(HashMap::new()),
            just_updated_version: Mutex::new(just_updated_version),
            activity_seq: AtomicU64::new(1),
            active_tasks: std::sync::atomic::AtomicUsize::new(0),
            last_trimmed_activity_seq: AtomicU64::new(0),
            last_trim_at: Mutex::new(None),
            exe_path,
        }
    }

    pub fn note_activity(&self) -> u64 {
        self.activity_seq
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1)
    }

    pub fn activity_seq(&self) -> u64 {
        self.activity_seq.load(Ordering::SeqCst)
    }

    pub fn begin_task(self: &Arc<Self>) -> ActiveTaskGuard {
        self.active_tasks.fetch_add(1, Ordering::SeqCst);
        self.note_activity();
        ActiveTaskGuard {
            state: Arc::clone(self),
        }
    }

    pub fn active_task_count(&self) -> usize {
        self.active_tasks.load(Ordering::SeqCst)
    }

    /// Check whether an idle working-set trim is warranted (new activity occurred since the last
    /// trim, no tasks are active, and the cooldown has elapsed). If so, atomically records the
    /// trim timestamp & activity sequence and returns `true`.
    pub fn try_claim_idle_trim(&self, min_cooldown: Duration) -> bool {
        if self.active_tasks.load(Ordering::SeqCst) > 0 {
            return false;
        }
        let seq = self.activity_seq.load(Ordering::SeqCst);
        if seq == self.last_trimmed_activity_seq.load(Ordering::SeqCst) {
            return false;
        }
        let mut guard = self.last_trim_at.lock_safe();
        if let Some(prev) = *guard {
            if prev.elapsed() < min_cooldown {
                return false;
            }
        }
        *guard = Some(Instant::now());
        self.last_trimmed_activity_seq.store(seq, Ordering::SeqCst);
        true
    }

    pub fn config_snapshot(&self) -> Arc<AppConfig> {
        let guard = self.config.read().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&guard)
    }

    pub fn update_config<F: FnOnce(&mut AppConfig)>(&self, f: F) -> Arc<AppConfig> {
        let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
        let mut next = (**guard).clone();
        f(&mut next);
        let arc = Arc::new(next);
        *guard = Arc::clone(&arc);
        arc
    }

    pub fn replace_config<F: FnOnce(&AppConfig) -> AppConfig>(
        &self,
        f: F,
    ) -> (Arc<AppConfig>, Arc<AppConfig>) {
        let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
        let prev = Arc::clone(&guard);
        let next = Arc::new(f(&prev));
        *guard = Arc::clone(&next);
        (prev, next)
    }

    pub fn try_update_window_geom(&self, key: &str, geom: [i32; 4]) -> bool {
        let Ok(mut guard) = self.config.try_write() else {
            return false;
        };
        if guard.window_geometry.get(key) == Some(&geom) {
            return false;
        }
        let mut next = (**guard).clone();
        next.window_geometry.insert(key.to_string(), geom);
        *guard = Arc::new(next);
        true
    }

    /// Persist the freshest in-memory config snapshot under `config_save_lock` so delayed
    /// background saves (e.g. window geometry or screencast token updates) can never
    /// overwrite newer settings written concurrently.
    pub async fn persist_current_config_serialized(&self) -> std::io::Result<()> {
        let _save_guard = self.config_save_lock.lock().await;
        let live_tok = self.capturer.restore_token();
        let cfg_snap = if !live_tok.is_empty() {
            self.update_config(|c| c.screencast_restore_token = live_tok)
        } else {
            self.config_snapshot()
        };
        tokio::task::spawn_blocking(move || cfg_snap.save())
            .await
            .map_err(|e| std::io::Error::other(format!("config save task failed: {e}")))?
    }

    pub fn sync_listener_config(&self, cfg: &AppConfig) {
        let mut lc = self.listener_cfg.lock_safe();
        lc.hotkeys = cfg.effective_hotkeys();
        lc.enable_mouse_selection = cfg.selection_popup_enabled()
            || (!cfg!(target_os = "macos")
                && (cfg.selection_hotkey_enabled() || cfg.gesture_uses_selection()));
        lc.enable_hover_lookup = cfg.enable_hover_lookup;
        lc.hover_modifier = cfg.hover_lookup_modifier.clone();
        lc.selection_hold_ms = cfg.selection_hold_ms;
        lc.hover_hold_ms = cfg.hover_hold_ms;
        lc.hover_delay_ms = cfg.hover_lookup_delay_ms;
        lc.enable_mouse_gestures = cfg.mouse_gestures.enabled;
        lc.gesture_button = cfg.mouse_gestures.button.clone();
        lc.gesture_min_distance_px = cfg.mouse_gestures.min_distance_px;
        lc.gesture_actions = cfg.mouse_gestures.actions.clone();
    }

    pub fn mark_internal_click(&self, label: impl Into<String>) {
        self.internal_clicks
            .lock_safe()
            .insert(label.into(), Instant::now());
    }

    pub fn mark_internal_clicks(&self, labels: &[&str]) {
        let now = Instant::now();
        let mut map = self.internal_clicks.lock_safe();
        for &lbl in labels {
            map.insert(lbl.to_string(), now);
        }
    }

    pub fn recent_popup_clicks(&self) -> (bool, bool, bool, bool) {
        let now = Instant::now();
        let m = self.internal_clicks.lock_safe();
        let check = |k: &str, ms: u64| {
            m.get(k)
                .map(|t| now.duration_since(*t) < Duration::from_millis(ms))
                .unwrap_or(false)
        };
        (
            check("pop", 220),
            check("hover", 220),
            check("overlay", 220),
            check("mini", 260),
        )
    }

    pub fn purge_expired_internal_clicks(&self, ttl: Duration) {
        self.internal_clicks
            .lock_safe()
            .retain(|_, ts| ts.elapsed() < ttl);
    }

    pub fn take_just_updated_version(&self) -> Option<String> {
        self.just_updated_version.lock_safe().take()
    }
}

#[derive(Clone, Debug)]
pub struct ThemeInfo {
    pub dark: bool,
    pub font_size: u32,
}

#[derive(Clone, Debug)]
pub struct QueryMeta {
    pub query_id: u64,
    pub query_text: String,
    pub original_chars: usize,
    pub translated_chars: usize,
    pub truncated: bool,
    pub detected_lang: String,
    pub detected_label: String,
    pub target_lang: String,
    pub target_label: String,
    pub services: Vec<ServiceCardInit>,
}

#[derive(Clone, Debug)]
pub struct ServiceCardInit {
    pub service_id: String,
    pub service_name: String,
    pub icon: String,
    pub auto_translate: bool,
    pub attempt_id: u64,
}

#[derive(Clone, Debug)]
pub struct SaveConfigResponse {
    pub ok: bool,
    pub conflicts: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct LogInfo {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct SecretStatus {
    pub backend: String,
    pub undecryptable_services: Vec<String>,
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn shortcut_invalidates_other_window_even_in_same_process() {
        let s = SelectionState::new();
        let id = s.begin_gesture();
        s.bind_window(id, Some((10, 3)));
        s.record_drag_span([0, 1, 2, 3]);
        assert!(s.finish_probe_ready(id, "old".into(), None, true));
        assert!(s.prepare_shortcut(id, Some((20, 3))));
        assert!(s.take_pending_for_trigger(Duration::from_secs(15)).is_none());
        assert!(s.recent_drag_span(Duration::from_secs(20)).is_none());
    }


    #[tokio::test]
    async fn unresolved_gesture_does_not_grant_hover_permission() {
        let sel = SelectionState::new();
        let id = sel.begin_gesture();
        sel.begin_probe(id);
        assert!(!sel.wait_for_probe(Duration::ZERO).await);
        assert!(sel.finish_probe_ready(id, "selected".into(), None, false));
        sel.end_probe(id);
        assert!(sel.wait_for_probe(Duration::ZERO).await);
        assert_eq!(sel.take_pending_for_trigger(Duration::from_secs(15)), Some(("selected".into(), None)));
    }

    #[test]
    fn a_new_deny_rule_rejects_the_original_popup_source() {
        let sel = SelectionState::new();
        let id = sel.begin_gesture();
        sel.set_source_app(id, Some("editor".into()));
        assert!(sel.finish_probe_ready(id, "private".into(), None, true));
        assert!(sel.take_permitted(Duration::from_secs(10), &["EDIT".into()]).is_none());
        assert!(sel.take_pending_for_trigger(Duration::from_secs(10)).is_none());
    }

    #[test]
    fn stale_probe_cannot_overwrite_newer_gesture_or_clear_inflight() {
        let sel = SelectionState::new();
        let g1 = sel.begin_gesture();
        sel.begin_probe(g1);

        let g2 = sel.begin_gesture();
        sel.begin_probe(g2);

        // Newer gesture B finishes fast
        assert!(sel.finish_probe_ready(g2, "second".into(), Some([100, 200, 80, 24]), false));
        sel.end_probe(g2);

        // Older slow gesture A finishes last: must be discarded and must not overwrite B
        assert!(!sel.finish_probe_ready(g1, "first".into(), Some([10, 20, 60, 24]), false));
        sel.end_probe(g1);

        let taken = sel.take_pending_for_trigger(Duration::from_secs(10));
        assert_eq!(taken, Some(("second".into(), Some([100, 200, 80, 24]))));
    }

    #[test]
    fn delayed_outside_click_cleanup_does_not_wipe_newer_selection() {
        let sel = SelectionState::new();
        let g1 = sel.begin_gesture();
        assert!(sel.finish_probe_ready(g1, "old".into(), Some([10, 10, 50, 20]), false));

        // Outside click captures g1 before sleeping 85ms; meanwhile user starts g2
        let g2 = sel.begin_gesture();
        assert!(sel.finish_probe_ready(g2, "new".into(), Some([300, 300, 50, 20]), false));

        // 85ms cleanup from g1 fires late: must NOT wipe g2
        sel.clear_pending_for_gesture(g1);
        let taken = sel.take_pending_for_trigger(Duration::from_secs(10));
        assert_eq!(taken, Some(("new".into(), Some([300, 300, 50, 20]))));
    }

    #[test]
    fn same_text_reselected_at_new_position_is_accepted_with_new_rect() {
        let sel = SelectionState::new();
        let g1 = sel.begin_gesture();
        assert!(sel.finish_probe_ready(g1, "Settings".into(), Some([20, 40, 70, 20]), false));
        assert_eq!(
            sel.take_pending_for_trigger(Duration::from_secs(10)),
            Some(("Settings".into(), Some([20, 40, 70, 20])))
        );

        // Same text selected at bottom of page -> must be accepted with updated rect
        let g2 = sel.begin_gesture();
        assert!(sel.finish_probe_ready(g2, "Settings".into(), Some([20, 640, 70, 20]), false));
        assert_eq!(
            sel.take_pending_for_trigger(Duration::from_secs(10)),
            Some(("Settings".into(), Some([20, 640, 70, 20])))
        );

        // Same text at the exact same spot when last_primary_text is still sticky -> rejected
        #[cfg(not(target_os = "linux"))]
        sel.set_last_primary_text("Settings".into());
        let g3 = sel.begin_gesture();
        assert!(!sel.finish_probe_ready(g3, "Settings".into(), Some([22, 642, 70, 20]), false));
        assert_eq!(sel.take_pending_for_trigger(Duration::from_secs(10)), None);
    }

    #[test]
    fn tray_snapshot_binds_matching_source_and_rejects_cross_window_cache() {
        let sel = SelectionState::new();
        let g1 = sel.begin_gesture();
        #[cfg(not(target_os = "macos"))]
        sel.bind_window(g1, Some((1001, 42)));
        #[cfg(target_os = "macos")]
        sel.bind_macos_pid(g1, 42);
        assert!(sel.finish_probe_ready(g1, "Hello world".into(), Some([10, 20, 80, 20]), true));

        // Same external target -> cached text is preserved for single consumption
        #[cfg(not(target_os = "macos"))]
        let same_target = Some((1001, 42));
        #[cfg(target_os = "macos")]
        let same_target = Some((0, 42));
        sel.begin_tray_interaction(same_target, Duration::from_secs(15));
        assert!(sel.is_tray_interaction_recent(Duration::from_secs(5)));
        let snap = sel
            .take_tray_snapshot(Duration::from_secs(15), &[])
            .expect("snapshot for matching target");
        assert_eq!(snap.target, same_target);
        assert_eq!(snap.cached_text, Some(("Hello world".into(), Some([10, 20, 80, 20]))));
        // Single consumption: second take returns None
        assert!(sel.take_tray_snapshot(Duration::from_secs(15), &[]).is_none());

        // Different window in same process (non-macOS) or different PID (macOS) -> no stale cache
        #[cfg(not(target_os = "macos"))]
        let other_target = Some((2002, 42));
        #[cfg(target_os = "macos")]
        let other_target = Some((0, 99));
        sel.begin_tray_interaction(other_target, Duration::from_secs(15));
        let snap2 = sel
            .take_tray_snapshot(Duration::from_secs(15), &[])
            .expect("snapshot for live read of new target");
        assert_eq!(snap2.target, other_target);
        assert!(snap2.cached_text.is_none());

        // New gesture invalidates any armed tray snapshot
        sel.begin_tray_interaction(same_target, Duration::from_secs(15));
        let _g2 = sel.begin_gesture();
        assert!(!sel.is_tray_interaction_recent(Duration::from_secs(5)));
        assert!(sel.take_tray_snapshot(Duration::from_secs(15), &[]).is_none());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn untracked_foreground_does_not_wipe_pending_selection() {
        let sel = SelectionState::new();
        let g1 = sel.begin_gesture();
        sel.bind_window(g1, None);
        assert!(sel.finish_probe_ready(g1, "Ubuntu Wayland".into(), None, true));
        assert!(sel.prepare_shortcut(g1, None));
        assert_eq!(
            sel.take_pending_for_trigger(Duration::from_secs(10)),
            Some(("Ubuntu Wayland".into(), None))
        );
        #[cfg(target_os = "linux")]
        assert!(!sel.foreign_primary(g1, None, "Ubuntu Wayland"));
    }

    #[test]
    fn hover_cancel_if_seq_only_invalidates_matching_generation() {
        let hover = HoverState::new();
        let g1 = hover.seq.fetch_add(1, Ordering::SeqCst) + 1;
        hover.card_hovered.store(true, Ordering::SeqCst);
        // Stale generation cannot cancel newer card
        assert!(!hover.cancel_if_seq(g1.wrapping_sub(1)));
        assert_eq!(hover.seq.load(Ordering::SeqCst), g1);
        assert!(hover.card_hovered.load(Ordering::SeqCst));
        // Matching generation cancels & resets flags
        assert!(hover.cancel_if_seq(g1));
        assert_ne!(hover.seq.load(Ordering::SeqCst), g1);
        assert!(!hover.card_hovered.load(Ordering::SeqCst));
    }

    #[test]
    fn idle_trim_tracks_activity_across_short_bursts_and_active_tasks() {
        let st = Arc::new(AppState::new(
            AppConfig::default(),
            Arc::new(ServiceEngine::new("none", "")),
            Arc::new(SilentCapturer::new(String::new())),
            Arc::new(Mutex::new(ListenerConfig::default())),
            None,
            String::new(),
        ));
        // Initial idle trim succeeds once (t=10s)
        assert!(st.try_claim_idle_trim(Duration::ZERO));
        // Repeated idle check without new activity is skipped
        assert!(!st.try_claim_idle_trim(Duration::ZERO));
        // Short windowless task (t=30s..34s) blocks trim while running, then enables next trim
        {
            let _guard = st.begin_task();
            assert!(!st.try_claim_idle_trim(Duration::ZERO));
        }
        // After task exits (t=34s / 310s), new activity triggers one trim
        assert!(st.try_claim_idle_trim(Duration::ZERO));
        // Cooldown prevents rapid back-to-back trims
        st.note_activity();
        assert!(!st.try_claim_idle_trim(Duration::from_secs(60)));
    }
}
