//! Application-wide shared state and concurrency invariants.

use serde::Serialize;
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
use crate::ui_host::{HoverStatePayload, OverlayBlockUpdate, OverlayStatePayload};

pub const MAX_SELECTION_CHARS: usize = 8000;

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

pub type SnipReplyTx = tokio::sync::oneshot::Sender<Option<(usize, [f64; 4])>>;

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct SnipGeom {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f64,
    pub has_cursor: bool,
}

/// State owned by the main translation window (`mini`) and its active translation queries.
pub struct MiniState {
    pub pinned: AtomicBool,
    shown_at_ms: AtomicU64,
    geom_at_ms: AtomicU64,
    pub geom_save_gen: AtomicU64,
    pub query_seq: AtomicU64,
    active_query_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl MiniState {
    pub fn new() -> Self {
        Self {
            pinned: AtomicBool::new(false),
            shown_at_ms: AtomicU64::new(0),
            geom_at_ms: AtomicU64::new(0),
            geom_save_gen: AtomicU64::new(0),
            query_seq: AtomicU64::new(0),
            active_query_tasks: Mutex::new(Vec::new()),
        }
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
        for h in tasks {
            h.abort();
        }
    }

    pub fn extend_query_tasks(&self, spawned: Vec<tokio::task::JoinHandle<()>>) {
        self.active_query_tasks.lock_safe().extend(spawned);
    }

    pub fn push_query_task(&self, handle: tokio::task::JoinHandle<()>) {
        self.active_query_tasks.lock_safe().push(handle);
    }
}

impl Default for MiniState {
    fn default() -> Self {
        Self::new()
    }
}

/// State owned by the hover OCR lookup card (`hover`).
pub struct HoverState {
    pub seq: AtomicU64,
    pub card_hovered: AtomicBool,
    latest_state: Mutex<Option<HoverStatePayload>>,
}

impl HoverState {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            card_hovered: AtomicBool::new(false),
            latest_state: Mutex::new(None),
        }
    }

    pub fn set_latest_state(&self, payload: HoverStatePayload) {
        *self.latest_state.lock_safe() = Some(payload);
    }

    pub fn latest_state_snapshot(&self) -> Option<HoverStatePayload> {
        self.latest_state.lock_safe().clone()
    }

    pub fn reset(&self) {
        self.card_hovered.store(false, Ordering::SeqCst);
        *self.latest_state.lock_safe() = None;
    }
}

impl Default for HoverState {
    fn default() -> Self {
        Self::new()
    }
}

struct OverlayInner {
    latest_state: Option<OverlayStatePayload>,
    latest_blocks: Vec<OverlayBlockUpdate>,
}

/// State owned by the in-place translation overlay (`overlay`).
pub struct OverlayState {
    pub seq: AtomicU64,
    pub pinned: AtomicBool,
    inner: Mutex<OverlayInner>,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            pinned: AtomicBool::new(false),
            inner: Mutex::new(OverlayInner {
                latest_state: None,
                latest_blocks: Vec::new(),
            }),
        }
    }

    pub fn set_state(&self, payload: OverlayStatePayload) {
        let mut guard = self.inner.lock_safe();
        guard.latest_state = Some(payload);
        guard.latest_blocks.clear();
    }

    pub fn push_block(&self, payload: OverlayBlockUpdate) {
        self.inner.lock_safe().latest_blocks.push(payload);
    }

    pub fn snapshot(&self) -> OverlaySnapshot {
        let guard = self.inner.lock_safe();
        OverlaySnapshot {
            state: guard.latest_state.clone(),
            updates: guard.latest_blocks.clone(),
        }
    }

    pub fn reset(&self) {
        self.pinned.store(false, Ordering::SeqCst);
        let mut guard = self.inner.lock_safe();
        guard.latest_state = None;
        guard.latest_blocks.clear();
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self::new()
    }
}

struct SelectionInner {
    pending: PendingSelection,
    last_primary_text: String,
    last_gesture_at: Instant,
}

pub struct SelectionState {
    pub probe_inflight: AtomicBool,
    inner: Mutex<SelectionInner>,
}

impl SelectionState {
    pub fn new() -> Self {
        Self {
            probe_inflight: AtomicBool::new(false),
            inner: Mutex::new(SelectionInner {
                pending: PendingSelection::None,
                last_primary_text: String::new(),
                last_gesture_at: Instant::now() - Duration::from_secs(60),
            }),
        }
    }

    pub fn record_gesture(&self) {
        self.inner.lock_safe().last_gesture_at = Instant::now();
    }

    #[cfg(not(target_os = "linux"))]
    pub fn last_gesture_within(&self, window: Duration) -> bool {
        self.inner.lock_safe().last_gesture_at.elapsed() < window
    }

    pub fn set_pending(&self, text: String, rect: Option<[i32; 4]>) {
        self.inner.lock_safe().pending = PendingSelection::Ready {
            text,
            at: Instant::now(),
            rect,
        };
    }

    pub fn clear_pending(&self) {
        self.inner.lock_safe().pending = PendingSelection::None;
    }

    pub fn purge_expired_pending(&self) {
        let mut guard = self.inner.lock_safe();
        if guard.pending.is_expired() {
            guard.pending = PendingSelection::None;
        }
    }

    pub fn take_pending_for_trigger(&self, max_age: Duration) -> Option<(String, Option<[i32; 4]>)> {
        let mut guard = self.inner.lock_safe();
        let prev = std::mem::replace(&mut guard.pending, PendingSelection::None);
        match prev {
            PendingSelection::Ready { text, at, rect }
                if at.elapsed() < max_age && !text.is_empty() =>
            {
                #[cfg(not(target_os = "linux"))]
                guard.last_primary_text.clear();
                #[cfg(target_os = "linux")]
                {
                    guard.last_primary_text = text.clone();
                }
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

struct SnipInner {
    tx: Option<SnipReplyTx>,
}

pub struct SnipState {
    pub ocr_capturing: AtomicBool,
    inner: Mutex<SnipInner>,
}

impl SnipState {
    pub fn new() -> Self {
        Self {
            ocr_capturing: AtomicBool::new(false),
            inner: Mutex::new(SnipInner { tx: None }),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn set_tx(&self, tx: SnipReplyTx) {
        self.inner.lock_safe().tx = Some(tx);
    }

    pub fn take_tx(&self) -> Option<SnipReplyTx> {
        self.inner.lock_safe().tx.take()
    }
}

impl Default for SnipState {
    fn default() -> Self {
        Self::new()
    }
}

pub struct AppState {
    config: RwLock<Arc<AppConfig>>,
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
            exe_path,
        }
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

    pub fn sync_listener_config(&self, cfg: &AppConfig) {
        let mut lc = self.listener_cfg.lock_safe();
        lc.hotkeys = cfg.effective_hotkeys();
        lc.enable_mouse_selection =
            cfg.selection_popup_enabled() || cfg.selection_hotkey_enabled();
        lc.enable_hover_lookup = cfg.enable_hover_lookup;
        lc.hover_modifier = cfg.hover_lookup_modifier.clone();
        lc.hover_delay_ms = cfg.hover_lookup_delay_ms;
    }

    pub fn mark_internal_click(&self, label: impl Into<String>) {
        if let Ok(mut map) = self.internal_clicks.try_lock() {
            map.insert(label.into(), Instant::now());
        }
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
        self.internal_clicks
            .try_lock()
            .map(|m| {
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
            })
            .unwrap_or((false, false, false, false))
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

#[derive(Serialize, Clone, Debug)]
pub struct ThemeInfo {
    pub dark: bool,
    pub font_size: u32,
    pub theme_mode: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct QueryMeta {
    pub query_id: u64,
    pub query_text: String,
    pub detected_lang: String,
    pub detected_label: String,
    pub target_lang: String,
    pub target_label: String,
    pub services: Vec<ServiceCardInit>,
}

#[derive(Serialize, Clone, Debug)]
pub struct ServiceCardInit {
    pub service_id: String,
    pub service_name: String,
    pub icon: String,
    pub auto_translate: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct SaveConfigResponse {
    pub ok: bool,
    pub conflicts: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct LogInfo {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct OverlaySnapshot {
    pub state: Option<OverlayStatePayload>,
    pub updates: Vec<OverlayBlockUpdate>,
}

#[derive(Serialize, Clone, Debug)]
pub struct SecretStatus {
    pub backend: String,
    pub undecryptable_services: Vec<String>,
}
