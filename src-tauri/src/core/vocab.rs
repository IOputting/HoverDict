use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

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

fn vocab_store() -> &'static Mutex<Vec<VocabEntry>> {
    static STORE: OnceLock<Mutex<Vec<VocabEntry>>> = OnceLock::new();
    STORE.get_or_init(|| {
        let loaded = fs::read_to_string(vocab_path())
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<VocabEntry>>(&s).ok())
            .unwrap_or_default();
        Mutex::new(loaded)
    })
}

fn history_store() -> &'static Mutex<Vec<HistoryEntry>> {
    static STORE: OnceLock<Mutex<Vec<HistoryEntry>>> = OnceLock::new();
    STORE.get_or_init(|| {
        let loaded = fs::read_to_string(history_path())
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<HistoryEntry>>(&s).ok())
            .unwrap_or_default();
        Mutex::new(loaded)
    })
}

fn norm_key(s: &str) -> String {
    s.trim().to_lowercase()
}

pub fn list_vocab() -> Vec<VocabEntry> {
    vocab_store().lock_safe().clone()
}

pub fn is_saved(word: &str) -> bool {
    let key = norm_key(word);
    if key.is_empty() {
        return false;
    }
    vocab_store()
        .lock_safe()
        .iter()
        .any(|e| norm_key(&e.word) == key)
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
    let mut guard = vocab_store().lock_safe();
    if let Some(pos) = guard.iter().position(|e| norm_key(&e.word) == key) {
        guard.remove(pos);
        atomic_write_json(&vocab_path(), &*guard);
        return false;
    }
    let now = now_unix_secs();
    guard.insert(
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
    if guard.len() > MAX_VOCAB_ENTRIES {
        guard.truncate(MAX_VOCAB_ENTRIES);
    }
    atomic_write_json(&vocab_path(), &*guard);
    true
}

pub fn delete_vocab(word: &str) -> Vec<VocabEntry> {
    let key = norm_key(word);
    let mut guard = vocab_store().lock_safe();
    guard.retain(|e| norm_key(&e.word) != key);
    atomic_write_json(&vocab_path(), &*guard);
    guard.clone()
}

pub fn bump_review(word: &str) -> Vec<VocabEntry> {
    let key = norm_key(word);
    let mut guard = vocab_store().lock_safe();
    let mut changed = false;
    if let Some(entry) = guard.iter_mut().find(|e| norm_key(&e.word) == key) {
        entry.review_count = entry.review_count.saturating_add(1);
        entry.updated_at = now_unix_secs();
        changed = true;
    }
    if changed {
        atomic_write_json(&vocab_path(), &*guard);
    }
    guard.clone()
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
    history_store().lock_safe().clone()
}

pub fn record_history(text: &str, summary: &str, lang: &str) {
    let clean = text.trim();
    if clean.is_empty() {
        return;
    }
    let mut guard = history_store().lock_safe();
    if let Some(pos) = guard.iter().position(|e| e.text == clean) {
        let mut existing = guard.remove(pos);
        if !summary.trim().is_empty() {
            existing.summary = summary.trim().to_string();
        }
        if !lang.trim().is_empty() {
            existing.lang = lang.trim().to_string();
        }
        existing.timestamp = now_unix_secs();
        guard.insert(0, existing);
    } else {
        guard.insert(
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
    if guard.len() > MAX_HISTORY_ENTRIES {
        guard.truncate(MAX_HISTORY_ENTRIES);
    }
    atomic_write_json(&history_path(), &*guard);
}

pub fn clear_history() {
    let mut guard = history_store().lock_safe();
    guard.clear();
    atomic_write_json(&history_path(), &*guard);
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
