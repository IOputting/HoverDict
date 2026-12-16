use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::core::cache::PENDING_SELECTION_TTL;
use crate::core::config::AppConfig;
use crate::core::sync::LockExt;
use crate::platform::hotkeys::ListenerConfig;
use crate::platform::screencast::SilentCapturer;
use crate::services::ServiceEngine;

pub const MAX_SELECTION_CHARS: usize = 8000;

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
    pub shown_at: Mutex<Instant>,
    pub geom_at: Mutex<Instant>,
    pub geom_save_gen: AtomicU64,
    pub query_seq: AtomicU64,
    pub active_query_tasks: Mutex<Vec<tauri::async_runtime::JoinHandle<()>>>,
}

impl MiniState {
    pub fn new() -> Self {
        let past = Instant::now() - Duration::from_secs(10);
        Self {
            pinned: AtomicBool::new(false),
            shown_at: Mutex::new(past),
            geom_at: Mutex::new(past),
            geom_save_gen: AtomicU64::new(0),
            query_seq: AtomicU64::new(0),
            active_query_tasks: Mutex::new(Vec::new()),
        }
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
    pub latest_state: Mutex<Option<serde_json::Value>>,
}

impl HoverState {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            card_hovered: AtomicBool::new(false),
            latest_state: Mutex::new(None),
        }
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

/// State owned by the in-place translation overlay (`overlay`).
pub struct OverlayState {
    pub seq: AtomicU64,
    pub pinned: AtomicBool,
    pub latest_state: Mutex<Option<serde_json::Value>>,
    pub latest_blocks: Mutex<Vec<serde_json::Value>>,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            pinned: AtomicBool::new(false),
            latest_state: Mutex::new(None),
            latest_blocks: Mutex::new(Vec::new()),
        }
    }

    pub fn reset(&self) {
        self.pinned.store(false, Ordering::SeqCst);
        *self.latest_state.lock_safe() = None;
        self.latest_blocks.lock_safe().clear();
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self::new()
    }
}

/// State tracking mouse/double-click text selection capture.
pub struct SelectionState {
    pub probe_inflight: AtomicBool,
    pub pending: Mutex<PendingSelection>,
    pub last_primary_text: Mutex<String>,
    pub last_gesture_at: Mutex<Instant>,
}

impl SelectionState {
    pub fn new() -> Self {
        Self {
            probe_inflight: AtomicBool::new(false),
            pending: Mutex::new(PendingSelection::None),
            last_primary_text: Mutex::new(String::new()),
            last_gesture_at: Mutex::new(Instant::now() - Duration::from_secs(60)),
        }
    }
}

impl Default for SelectionState {
    fn default() -> Self {
        Self::new()
    }
}

/// State for interactive OCR region capture and Linux PipeWire snip windows.
pub struct SnipState {
    pub ocr_capturing: AtomicBool,
    pub data_urls: Mutex<Vec<String>>,
    pub geoms: Mutex<HashMap<String, SnipGeom>>,
    pub tx: Mutex<Option<SnipReplyTx>>,
}

impl SnipState {
    pub fn new() -> Self {
        Self {
            ocr_capturing: AtomicBool::new(false),
            data_urls: Mutex::new(Vec::new()),
            geoms: Mutex::new(HashMap::new()),
            tx: Mutex::new(None),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn clear_buffers(&self) {
        self.data_urls.lock_safe().clear();
        self.geoms.lock_safe().clear();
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
