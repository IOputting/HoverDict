use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::core::config::config_dir;
use crate::core::sync::LockExt;

const MAX_VOCAB_ENTRIES: usize = 2000;
const MAX_HISTORY_ENTRIES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VocabEntry {
    pub word: String,
    pub phonetic: String,
    pub meaning: String,
    pub lang: String,
    pub tags: Vec<String>,
    pub review_count: u32,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Default for VocabEntry {
    fn default() -> Self {
        Self {
            word: String::new(),
            phonetic: String::new(),
            meaning: String::new(),
            lang: "en".into(),
            tags: Vec::new(),
            review_count: 0,
            created_at: 0,
            updated_at: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryEntry {
    pub text: String,
    pub summary: String,
    pub lang: String,
    pub timestamp: u64,
}

impl Default for HistoryEntry {
    fn default() -> Self {
        Self {
            text: String::new(),
            summary: String::new(),
            lang: "auto".into(),
            timestamp: 0,
        }
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn vocab_path() -> PathBuf {
    config_dir().join("vocab.json")
}

fn history_path() -> PathBuf {
    config_dir().join("history.json")
}

fn atomic_write_json<T: Serialize>(path: &PathBuf, data: &T) {
    let Ok(raw) = serde_json::to_string_pretty(data) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, raw).is_ok() && fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

struct VocabStore {
    entries: Vec<VocabEntry>,
    keys: HashSet<String>,
    dirty: bool,
}

struct HistoryStore {
    entries: Vec<HistoryEntry>,
    dirty: bool,
}

static VOCAB_STORE: OnceLock<Mutex<VocabStore>> = OnceLock::new();
static HISTORY_STORE: OnceLock<Mutex<HistoryStore>> = OnceLock::new();
static VOCAB_FLUSH_GEN: AtomicU64 = AtomicU64::new(0);
static HISTORY_FLUSH_GEN: AtomicU64 = AtomicU64::new(0);

fn vocab_store() -> &'static Mutex<VocabStore> {
    VOCAB_STORE.get_or_init(|| {
        let loaded = fs::read_to_string(vocab_path())
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<VocabEntry>>(&s).ok())
            .unwrap_or_default();
        let keys = loaded.iter().map(|e| norm_key(&e.word)).collect();
        Mutex::new(VocabStore {
            entries: loaded,
            keys,
            dirty: false,
        })
    })
}

fn history_store() -> &'static Mutex<HistoryStore> {
    HISTORY_STORE.get_or_init(|| {
        let loaded = fs::read_to_string(history_path())
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<HistoryEntry>>(&s).ok())
            .unwrap_or_default();
        Mutex::new(HistoryStore {
            entries: loaded,
            dirty: false,
        })
    })
}

fn flush_vocab_now() {
    let Some(store) = VOCAB_STORE.get() else {
        return;
    };
    let snapshot = {
        let mut guard = store.lock_safe();
        if !guard.dirty {
            None
        } else {
            guard.dirty = false;
            Some(guard.entries.clone())
        }
    };
    if let Some(entries) = snapshot {
        atomic_write_json(&vocab_path(), &entries);
    }
}

fn flush_history_now() {
    let Some(store) = HISTORY_STORE.get() else {
        return;
    };
    let snapshot = {
        let mut guard = store.lock_safe();
        if !guard.dirty {
            None
        } else {
            guard.dirty = false;
            Some(guard.entries.clone())
        }
    };
    if let Some(entries) = snapshot {
        atomic_write_json(&history_path(), &entries);
    }
}

pub fn flush_pending_writes() {
    flush_vocab_now();
    flush_history_now();
}

fn schedule_vocab_flush() {
    let gen = VOCAB_FLUSH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = std::thread::Builder::new()
        .name("hoverdict-vocab-flush".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            if VOCAB_FLUSH_GEN.load(Ordering::SeqCst) == gen {
                flush_vocab_now();
            }
        });
}

fn schedule_history_flush() {
    let gen = HISTORY_FLUSH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = std::thread::Builder::new()
        .name("hoverdict-hist-flush".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            if HISTORY_FLUSH_GEN.load(Ordering::SeqCst) == gen {
                flush_history_now();
            }
        });
}

fn norm_key(s: &str) -> String {
    s.trim().to_lowercase()
}

pub fn list_vocab() -> Vec<VocabEntry> {
    vocab_store().lock_safe().entries.clone()
}

pub fn is_saved(word: &str) -> bool {
    let key = norm_key(word);
    if key.is_empty() {
        return false;
    }
    vocab_store().lock_safe().keys.contains(&key)
}

pub fn toggle_vocab(
    word: &str,
    phonetic: &str,
    meaning: &str,
    lang: &str,
    tags: Vec<String>,
) -> bool {
    let w = word.trim();
    if w.is_empty() {
        return false;
    }
    let key = norm_key(w);
    let saved = {
        let mut guard = vocab_store().lock_safe();
        if guard.keys.contains(&key) {
            if let Some(pos) = guard.entries.iter().position(|e| norm_key(&e.word) == key) {
                guard.entries.remove(pos);
            }
            guard.keys.remove(&key);
            guard.dirty = true;
            false
        } else {
            let now = now_unix_secs();
            guard.entries.insert(
                0,
                VocabEntry {
                    word: w.to_string(),
                    phonetic: phonetic.trim().to_string(),
                    meaning: meaning.trim().to_string(),
                    lang: if lang.trim().is_empty() {
                        "auto".into()
                    } else {
                        lang.trim().to_string()
                    },
                    tags: tags
                        .into_iter()
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect(),
                    review_count: 0,
                    created_at: now,
                    updated_at: now,
                },
            );
            guard.keys.insert(key);
            let store = &mut *guard;
            if store.entries.len() > MAX_VOCAB_ENTRIES {
                for evicted in store.entries.drain(MAX_VOCAB_ENTRIES..) {
                    store.keys.remove(&norm_key(&evicted.word));
                }
            }
            store.dirty = true;
            true
        }
    };
    schedule_vocab_flush();
    saved
}

pub fn delete_vocab(word: &str) -> Vec<VocabEntry> {
    let key = norm_key(word);
    let out = {
        let mut guard = vocab_store().lock_safe();
        guard.entries.retain(|e| norm_key(&e.word) != key);
        guard.keys.remove(&key);
        guard.dirty = true;
        guard.entries.clone()
    };
    schedule_vocab_flush();
    out
}

pub fn bump_review(word: &str) -> Vec<VocabEntry> {
    let key = norm_key(word);
    let (changed, out) = {
        let mut guard = vocab_store().lock_safe();
        let mut changed = false;
        if let Some(entry) = guard.entries.iter_mut().find(|e| norm_key(&e.word) == key) {
            entry.review_count = entry.review_count.saturating_add(1);
            entry.updated_at = now_unix_secs();
            guard.dirty = true;
            changed = true;
        }
        (changed, guard.entries.clone())
    };
    if changed {
        schedule_vocab_flush();
    }
    out
}

pub fn format_export(entries: &[VocabEntry], format: &str) -> String {
    match format.to_ascii_lowercase().as_str() {
        "anki" | "tsv" => {
            let clean_tsv = |s: &str| {
                s.replace('\t', " ")
                    .replace("\r\n", "<br>")
                    .replace('\n', "<br>")
            };
            entries
                .iter()
                .map(|e| {
                    let front = clean_tsv(&e.word);
                    let back = if e.phonetic.is_empty() {
                        clean_tsv(&e.meaning)
                    } else {
                        format!("{}<br>{}", clean_tsv(&e.phonetic), clean_tsv(&e.meaning))
                    };
                    let tags = if e.tags.is_empty() {
                        "HoverDict".to_string()
                    } else {
                        e.tags
                            .iter()
                            .map(|t| t.replace(' ', "_"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    };
                    format!("{front}\t{back}\t{tags}")
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        "csv" => {
            let esc_csv = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
            let mut lines = Vec::with_capacity(entries.len() + 1);
            lines.push("\u{FEFF}Word,Phonetic,Meaning,Lang,Reviews,Tags".to_string());
            for e in entries {
                lines.push(format!(
                    "{},{},{},{},{},{}",
                    esc_csv(&e.word),
                    esc_csv(&e.phonetic),
                    esc_csv(&e.meaning),
                    esc_csv(&e.lang),
                    e.review_count,
                    esc_csv(&e.tags.join(";")),
                ));
            }
            lines.join("\n")
        }
        _ => {
            let esc_md = |s: &str| {
                s.replace('|', "\\|")
                    .replace("\r\n", "<br>")
                    .replace('\n', "<br>")
            };
            let mut lines = Vec::with_capacity(entries.len() + 2);
            lines.push("| Word | Phonetic | Meaning | Reviews |".to_string());
            lines.push("| :--- | :--- | :--- | :---: |".to_string());
            for e in entries {
                lines.push(format!(
                    "| {} | {} | {} | {} |",
                    esc_md(&e.word),
                    esc_md(&e.phonetic),
                    esc_md(&e.meaning),
                    e.review_count,
                ));
            }
            lines.join("\n")
        }
    }
}

pub fn export_vocab(format: &str) -> String {
    let entries = list_vocab();
    format_export(&entries, format)
}

pub fn list_history() -> Vec<HistoryEntry> {
    history_store().lock_safe().entries.clone()
}

pub fn record_history(text: &str, summary: &str, lang: &str) {
    let clean = text.trim();
    if clean.is_empty() {
        return;
    }
    {
        let mut guard = history_store().lock_safe();
        if let Some(pos) = guard.entries.iter().position(|e| e.text == clean) {
            let mut existing = guard.entries.remove(pos);
            if !summary.trim().is_empty() {
                existing.summary = summary.trim().to_string();
            }
            if !lang.trim().is_empty() {
                existing.lang = lang.trim().to_string();
            }
            existing.timestamp = now_unix_secs();
            guard.entries.insert(0, existing);
        } else {
            guard.entries.insert(
                0,
                HistoryEntry {
                    text: clean.to_string(),
                    summary: summary.trim().to_string(),
                    lang: if lang.trim().is_empty() {
                        "auto".into()
                    } else {
                        lang.trim().to_string()
                    },
                    timestamp: now_unix_secs(),
                },
            );
        }
        if guard.entries.len() > MAX_HISTORY_ENTRIES {
            guard.entries.truncate(MAX_HISTORY_ENTRIES);
        }
        guard.dirty = true;
    }
    schedule_history_flush();
}

pub fn clear_history() {
    {
        let mut guard = history_store().lock_safe();
        guard.entries.clear();
        guard.dirty = true;
    }
    schedule_history_flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_formats_anki_csv_and_markdown() {
        let items = vec![VocabEntry {
            word: "ephemeral".into(),
            phonetic: "/ɪˈfem.ər.əl/".into(),
            meaning: "adj. 短暂的；瞬息的".into(),
            lang: "en".into(),
            tags: vec!["GRE".into()],
            review_count: 2,
            created_at: 1,
            updated_at: 2,
        }];
        let anki = format_export(&items, "anki");
        assert_eq!(
            anki,
            "ephemeral\t/ɪˈfem.ər.əl/<br>adj. 短暂的；瞬息的\tGRE"
        );
        let csv = format_export(&items, "csv");
        assert!(csv.starts_with('\u{FEFF}'));
        assert!(csv.contains("\"ephemeral\",\"/ɪˈfem.ər.əl/\""));
        let md = format_export(&items, "markdown");
        assert!(md.contains("| ephemeral | /ɪˈfem.ər.əl/ | adj. 短暂的；瞬息的 | 2 |"));
    }
}
