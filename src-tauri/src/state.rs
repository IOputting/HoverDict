use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::core::cache::PENDING_SELECTION_TTL;
use crate::core::config::AppConfig;
use crate::core::sync::LockExt;
use crate::platform::hotkeys::ListenerConfig;
use crate::platform::screencast::SilentCapturer;
use crate::services::ServiceEngine;

pub const MAX_SELECTION_CHARS: usize = 8000;

/// Monotonic milliseconds relative to process startup (shifted by 60s so `0` always means
/// "far in the past / never recorded"), enabling lock-free atomic timestamps.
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
    active_query_tasks: Mutex<Vec<tauri::async_runtime::JoinHandle<()>>>,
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

    pub fn extend_query_tasks(&self, spawned: Vec<tauri::async_runtime::JoinHandle<()>>) {
        self.active_query_tasks.lock_safe().extend(spawned);
    }

    pub fn push_query_task(&self, handle: tauri::async_runtime::JoinHandle<()>) {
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
    latest_state: Mutex<Option<serde_json::Value>>,
}

impl HoverState {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            card_hovered: AtomicBool::new(false),
            latest_state: Mutex::new(None),
        }
    }

    pub fn set_latest_state(&self, payload: serde_json::Value) {
        *self.latest_state.lock_safe() = Some(payload);
    }

    pub fn latest_state_snapshot(&self) -> Option<serde_json::Value> {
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
    latest_state: Option<serde_json::Value>,
    latest_blocks: Vec<serde_json::Value>,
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

    pub fn set_state(&self, payload: serde_json::Value) {
        let mut guard = self.inner.lock_safe();
        guard.latest_state = Some(payload);
        guard.latest_blocks.clear();
    }

    pub fn push_block(&self, payload: serde_json::Value) {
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

/// State tracking mouse/double-click text selection capture.
/// All mutable fields are guarded by a single leaf mutex to prevent nested locking.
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

    /// Atomically consumes a fresh pending selection (if within `max_age` and non-empty)
    /// and updates `last_primary_text` according to platform semantics.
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

    /// Updates `last_primary_text` and returns `true` if `text` should be accepted
    /// (either it differs from the previous value or `allow_same` is true).
    pub fn accept_if_changed(&self, text: &str, allow_same: bool) -> bool {
        let mut guard = self.inner.lock_safe();
        if guard.last_primary_text == text && !allow_same {
            return false;
        }
        guard.last_primary_text = text.to_string();
        true
    }

    /// Linux single-modifier selection hotkey deduplication (single-lock transaction).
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
    data_urls: Vec<String>,
    geoms: HashMap<String, SnipGeom>,
    tx: Option<SnipReplyTx>,
}

/// State for interactive OCR region capture and Linux PipeWire snip windows.
pub struct SnipState {
    pub ocr_capturing: AtomicBool,
    inner: Mutex<SnipInner>,
}

impl SnipState {
    pub fn new() -> Self {
        Self {
            ocr_capturing: AtomicBool::new(false),
            inner: Mutex::new(SnipInner {
                data_urls: Vec::new(),
                geoms: HashMap::new(),
                tx: None,
            }),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn begin_session(
        &self,
        data_urls: Vec<String>,
        geoms: &[(String, SnipGeom)],
        tx: SnipReplyTx,
    ) {
        let mut guard = self.inner.lock_safe();
        guard.data_urls = data_urls;
        guard.geoms.clear();
        for (lbl, g) in geoms {
            guard.geoms.insert(lbl.clone(), *g);
        }
        guard.tx = Some(tx);
    }

    pub fn get_image(&self, idx: usize) -> String {
        self.inner
            .lock_safe()
            .data_urls
            .get(idx)
            .cloned()
            .unwrap_or_default()
    }

    pub fn get_geom(&self, label: &str) -> Option<SnipGeom> {
        self.inner.lock_safe().geoms.get(label).copied()
    }

    pub fn take_tx(&self) -> Option<SnipReplyTx> {
        self.inner.lock_safe().tx.take()
    }

    #[cfg(target_os = "linux")]
    pub fn clear_buffers(&self) {
        let mut guard = self.inner.lock_safe();
        guard.data_urls.clear();
        guard.geoms.clear();
    }
}

impl Default for SnipState {
    fn default() -> Self {
        Self::new()
    }
}

pub struct AppState {
    pub config: Mutex<Arc<AppConfig>>,
    pub engine: Arc<ServiceEngine>,
    pub capturer: Arc<SilentCapturer>,
    pub listener_cfg: Arc<Mutex<ListenerConfig>>,
    pub mini: MiniState,
    pub hover: HoverState,
    pub overlay: OverlayState,
    pub selection: SelectionState,
    pub snip: SnipState,
    pub internal_clicks: Mutex<HashMap<String, Instant>>,
    pub just_updated_version: Mutex<Option<String>>,
    pub exe_path: String,
}

impl AppState {
    pub fn config_snapshot(&self) -> Arc<AppConfig> {
        Arc::clone(&self.config.lock_safe())
    }

    pub fn update_config<F: FnOnce(&mut AppConfig)>(&self, f: F) -> Arc<AppConfig> {
        let mut guard = self.config.lock_safe();
        let mut next = (**guard).clone();
        f(&mut next);
        let arc = Arc::new(next);
        *guard = Arc::clone(&arc);
        arc
    }
}

#[derive(Serialize, Clone)]
pub struct ThemeInfo {
    pub dark: bool,
    pub font_size: u32,
    pub theme_mode: String,
}

#[derive(Serialize, Clone)]
pub struct QueryMeta {
    pub query_id: u64,
    pub query_text: String,
    pub detected_lang: String,
    pub detected_label: String,
    pub target_lang: String,
    pub target_label: String,
    pub services: Vec<ServiceCardInit>,
}

#[derive(Serialize, Clone)]
pub struct ServiceCardInit {
    pub service_id: String,
    pub service_name: String,
    pub icon: String,
    pub auto_translate: bool,
}

#[derive(Serialize, Clone)]
pub struct SaveConfigResponse {
    pub ok: bool,
    pub conflicts: Vec<String>,
}

#[derive(Serialize, Clone)]
pub struct LogInfo {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Serialize, Clone)]
pub struct OverlaySnapshot {
    pub state: Option<serde_json::Value>,
    pub updates: Vec<serde_json::Value>,
}

#[derive(Serialize, Clone)]
pub struct SecretStatus {
    pub backend: String,
    pub undecryptable_services: Vec<String>,
}
