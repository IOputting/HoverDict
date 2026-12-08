use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::core::cache::PENDING_SELECTION_TTL;
use crate::core::config::AppConfig;
use crate::platform::hotkeys::ListenerConfig;
use crate::platform::screencast::SilentCapturer;
use crate::platform::selection::TargetCtx;
use crate::services::ServiceEngine;

pub const MAX_SELECTION_CHARS: usize = 8000;

#[allow(dead_code)]
pub enum PendingSelection {
    None,
    Ready {
        text: String,
        at: Instant,
        rect: Option<[i32; 4]>,
    },
    Deferred { ctx: TargetCtx },
}

impl PendingSelection {
    pub fn is_expired(&self) -> bool {
        match self {
            Self::None => false,
            Self::Ready { at, .. } => at.elapsed() >= PENDING_SELECTION_TTL,
            Self::Deferred { ctx } => ctx.captured_at.elapsed() >= PENDING_SELECTION_TTL,
        }
    }
}

pub struct AppState {
    pub config: Mutex<AppConfig>,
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
    pub mini_shown_at: Mutex<Instant>,
    pub mini_geom_at: Mutex<Instant>,
    pub internal_clicks: Mutex<HashMap<String, Instant>>,
    pub pending_selection: Mutex<PendingSelection>,
    #[allow(dead_code)]
    pub last_primary_text: Mutex<String>,
    pub snip_data_urls: Mutex<Vec<String>>,
    pub snip_geoms: Mutex<HashMap<String, [i32; 4]>>,
    pub snip_tx: Mutex<Option<tokio::sync::oneshot::Sender<Option<(usize, [f64; 4])>>>>,
    pub just_updated_version: Mutex<Option<String>>,
    pub exe_path: String,
}

#[derive(Serialize, Clone)]
pub struct ThemeInfo {
    pub dark: bool,
    pub font_size: u32,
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
