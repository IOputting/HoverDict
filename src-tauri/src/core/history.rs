use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::config::config_dir;
use crate::core::text::truncate_chars;

const MAX_HISTORY_ITEMS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryItem {
    pub id: String,
    pub text: String,
    pub detected_lang: String,
    pub target_lang: String,
    pub summary: String,
    pub timestamp: u64,
    pub favorite: bool,
}

impl Default for HistoryItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            text: String::new(),
            detected_lang: "auto".into(),
            target_lang: "zh-CN".into(),
            summary: String::new(),
            timestamp: 0,
            favorite: false,
        }
    }
}

static HISTORY_STORE: OnceLock<Mutex<Vec<HistoryItem>>> = OnceLock::new();

fn history_path() -> PathBuf {
    config_dir().join("history.json")
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn store() -> &'static Mutex<Vec<HistoryItem>> {
    HISTORY_STORE.get_or_init(|| {
        let items = fs::read_to_string(history_path())
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<HistoryItem>>(&s).ok())
            .unwrap_or_default();
        Mutex::new(items)
    })
}

fn persist(items: &[HistoryItem]) {
    if let Ok(json) = serde_json::to_string_pretty(items) {
        let path = history_path();
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(tmp, path);
        }
    }
}

fn trim_history(items: &mut Vec<HistoryItem>) {
    let mut non_fav_seen = 0usize;
    items.retain(|item| {
        if item.favorite {
            true
        } else {
            non_fav_seen += 1;
            non_fav_seen <= MAX_HISTORY_ITEMS
        }
    });
}

pub fn list_history() -> Vec<HistoryItem> {
    store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn record_query(text: &str, detected_lang: &str, target_lang: &str) -> String {
    let cleaned = truncate_chars(text.trim(), 500);
    if cleaned.is_empty() {
        return String::new();
    }
    let now = now_epoch_secs();
    let (id, snapshot) = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard
            .iter()
            .position(|x| x.text == cleaned && x.target_lang == target_lang)
        {
            let mut existing = guard.remove(pos);
            existing.timestamp = now;
            existing.detected_lang = detected_lang.to_string();
            let eid = existing.id.clone();
            guard.insert(0, existing);
            (eid, guard.clone())
        } else {
            let new_id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
            guard.insert(
                0,
                HistoryItem {
                    id: new_id.clone(),
                    text: cleaned,
                    detected_lang: detected_lang.to_string(),
                    target_lang: target_lang.to_string(),
                    summary: String::new(),
                    timestamp: now,
                    favorite: false,
                },
            );
            trim_history(&mut guard);
            (new_id, guard.clone())
        }
    };
    persist(&snapshot);
    id
}

pub fn update_summary(text: &str, target_lang: &str, summary: &str) {
    let cleaned_text = truncate_chars(text.trim(), 500);
    let cleaned_sum = truncate_chars(summary.trim(), 240);
    if cleaned_text.is_empty() || cleaned_sum.is_empty() {
        return;
    }
    let snapshot = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = guard
            .iter_mut()
            .find(|x| x.text == cleaned_text && x.target_lang == target_lang)
        {
            if item.summary.is_empty() {
                item.summary = cleaned_sum;
                Some(guard.clone())
            } else {
                None
            }
        } else {
            None
        }
    };
    if let Some(snap) = snapshot {
        persist(&snap);
    }
}

pub fn toggle_favorite(id: &str) -> Vec<HistoryItem> {
    let snapshot = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = guard.iter_mut().find(|x| x.id == id) {
            item.favorite = !item.favorite;
        }
        guard.clone()
    };
    persist(&snapshot);
    snapshot
}

pub fn delete_item(id: &str) -> Vec<HistoryItem> {
    let snapshot = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|x| x.id != id);
        guard.clone()
    };
    persist(&snapshot);
    snapshot
}

pub fn clear_history(keep_favorites: bool) -> Vec<HistoryItem> {
    let snapshot = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        if keep_favorites {
            guard.retain(|x| x.favorite);
        } else {
            guard.clear();
        }
        guard.clone()
    };
    persist(&snapshot);
    snapshot
}

fn csv_escape(s: &str) -> String {
    let flat = s.replace('\r', " ").replace('\n', " ");
    if flat.contains(',') || flat.contains('"') {
        format!("\"{}\"", flat.replace('"', "\"\""))
    } else {
        flat
    }
}

pub fn export_items(format: &str, favorites_only: bool) -> String {
    let items: Vec<HistoryItem> = list_history()
        .into_iter()
        .filter(|x| !favorites_only || x.favorite)
        .collect();
    match format {
        "anki" | "tsv" => items
            .iter()
            .map(|x| {
                format!(
                    "{}\t{}",
                    x.text.replace(['\t', '\r', '\n'], " "),
                    x.summary.replace(['\t', '\r', '\n'], " ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        "csv" => {
            let mut lines = vec!["Source,Translation,From,To".to_string()];
            for x in &items {
                lines.push(format!(
                    "{},{},{},{}",
                    csv_escape(&x.text),
                    csv_escape(&x.summary),
                    csv_escape(&x.detected_lang),
                    csv_escape(&x.target_lang)
                ));
            }
            lines.join("\n")
        }
        _ => {
            let mut lines = vec!["# HoverDict 生词本".to_string(), String::new()];
            for x in &items {
                if x.summary.is_empty() {
                    lines.push(format!("- **{}**", x.text.replace('\n', " ")));
                } else {
                    lines.push(format!(
                        "- **{}** — {}",
                        x.text.replace('\n', " "),
                        x.summary.replace('\n', " ")
                    ));
                }
            }
            lines.join("\n")
        }
    }
}
