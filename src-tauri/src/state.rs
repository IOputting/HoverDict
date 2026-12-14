use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

pub struct AppState {
    pub config: Mutex<Arc<AppConfig>>,
    pub engine: Arc<ServiceEngine>,
    pub capturer: Arc<SilentCapturer>,
    pub listener_cfg: Arc<Mutex<ListenerConfig>>,
    pub query_seq: AtomicU64,
    pub hover_seq: AtomicU64,
    pub overlay_seq: AtomicU64,
    pub geom_save_gen: AtomicU64,
    pub mini_pinned: AtomicBool,
    pub overlay_pinned: AtomicBool,
    pub hover_card_hovered: AtomicBool,
    pub ocr_capturing: AtomicBool,
    pub selection_probe_inflight: AtomicBool,
    pub mini_shown_at: Mutex<Instant>,
    pub mini_geom_at: Mutex<Instant>,
    pub internal_clicks: Mutex<HashMap<String, Instant>>,
    pub pending_selection: Mutex<PendingSelection>,
    pub last_primary_text: Mutex<String>,
    pub last_selection_gesture_at: Mutex<Instant>,
    pub snip_data_urls: Mutex<Vec<String>>,
    pub snip_geoms: Mutex<HashMap<String, SnipGeom>>,
    pub snip_tx: Mutex<Option<SnipReplyTx>>,
    pub active_query_tasks: Mutex<Vec<tauri::async_runtime::JoinHandle<()>>>,
    pub latest_hover_state: Mutex<Option<serde_json::Value>>,
    pub latest_overlay_state: Mutex<Option<serde_json::Value>>,
    pub latest_overlay_blocks: Mutex<Vec<serde_json::Value>>,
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
