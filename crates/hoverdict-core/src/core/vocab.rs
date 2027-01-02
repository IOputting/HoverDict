use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::core::config::config_dir;
use crate::core::sync::LockExt;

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

fn atomic_write_json<T: Serialize + ?Sized>(path: &Path, data: &T) -> std::io::Result<()> {
    let raw = serde_json::to_string_pretty(data).map_err(std::io::Error::other)?;
    crate::core::config::atomic_write_bytes(path, raw.as_bytes(), false)
}

fn load_json_store<T: for<'de> Deserialize<'de>>(path: &Path, label: &str) -> (Vec<T>, bool) {
    match fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<Vec<T>>(&raw) {
            Ok(list) => (list, false),
            Err(e) => {
                let ts = now_unix_secs();
                let backup = path.with_extension(format!("json.corrupt.{ts}"));
                match fs::copy(path, &backup) {
                    Ok(_) => {
                        crate::core::log::warn(
                            label,
                            &format!(
                                "corrupt {label}.json ({e}), backed up to {}",
                                backup.display()
                            ),
                        );
                        (Vec::new(), false)
                    }
                    Err(copy_err) => {
                        crate::core::log::warn(
                            label,
                            &format!(
                                "corrupt {label}.json ({e}), backup failed ({copy_err}); disabling writes to preserve file"
                            ),
                        );
                        (Vec::new(), true)
                    }
                }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), false),
        Err(e) => {
            crate::core::log::warn(
                label,
                &format!("failed to read {label}.json ({e}); disabling writes to preserve file"),
            );
            (Vec::new(), true)
        }
    }
}

struct VocabStore {
    entries: Vec<VocabEntry>,
    keys: HashSet<String>,
    write_blocked: bool,
}

struct HistoryStore {
    entries: Vec<HistoryEntry>,
    version: u64,
    flushed_version: u64,
    write_blocked: bool,
}

static VOCAB_STORE: OnceLock<Mutex<VocabStore>> = OnceLock::new();
static HISTORY_STORE: OnceLock<Mutex<HistoryStore>> = OnceLock::new();
static HISTORY_FLUSH_LOCK: Mutex<()> = Mutex::new(());
static HISTORY_FLUSH_SCHEDULED: AtomicBool = AtomicBool::new(false);

fn vocab_store() -> &'static Mutex<VocabStore> {
    VOCAB_STORE.get_or_init(|| {
        let (loaded, write_blocked) = load_json_store::<VocabEntry>(&vocab_path(), "vocab");
        let keys = loaded.iter().map(|e| norm_key(&e.word)).collect();
        Mutex::new(VocabStore {
            entries: loaded,
            keys,
            write_blocked,
        })
    })
}

fn history_store() -> &'static Mutex<HistoryStore> {
    HISTORY_STORE.get_or_init(|| {
        let (loaded, write_blocked) = load_json_store::<HistoryEntry>(&history_path(), "history");
        Mutex::new(HistoryStore {
            entries: loaded,
            version: 0,
            flushed_version: 0,
            write_blocked,
        })
    })
}

// Called on the controller's blocking pool. Writers serialize under `vocab_store()`,
// mutate in place, and perform O(1) single-entry rollback if `atomic_write_json` fails.
fn persist_vocab_entries(entries: &[VocabEntry]) -> Result<(), String> {
    atomic_write_json(&vocab_path(), entries)
        .map_err(|e| format!("保存生词本失败，未应用更改：{e}"))
}

fn flush_history_now_result() -> Result<(), String> {
    let Some(store) = HISTORY_STORE.get() else {
        return Ok(());
    };
    let _flush_guard = HISTORY_FLUSH_LOCK.lock_safe();
    let snapshot = {
        let guard = store.lock_safe();
        if guard.write_blocked {
            return Err("历史记录文件加载异常，当前为只读保护模式，无法写入".into());
        }
        if guard.flushed_version >= guard.version {
            None
        } else {
            Some((guard.version, guard.entries.clone()))
        }
    };
    if let Some((ver, entries)) = snapshot {
        match atomic_write_json(&history_path(), &entries) {
            Ok(()) => {
                let mut guard = store.lock_safe();
                guard.flushed_version = guard.flushed_version.max(ver);
                Ok(())
            }
            Err(e) => {
                crate::core::log::warn("history", &format!("failed to save history.json: {e}"));
                Err(format!("写入历史记录文件失败: {e}"))
            }
        }
    } else {
        Ok(())
    }
}

fn flush_history_now() {
    let _ = flush_history_now_result();
}

pub fn flush_pending_writes() {
    // Wait for any in-progress vocabulary commit.
    if let Some(store) = VOCAB_STORE.get() { drop(store.lock_safe()); }
    flush_history_now();
}

fn schedule_history_flush() {
    if HISTORY_FLUSH_SCHEDULED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    if std::thread::Builder::new()
        .name("hoverdict-hist-flush".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            flush_history_now();
            HISTORY_FLUSH_SCHEDULED.store(false, Ordering::SeqCst);
            let still_dirty = HISTORY_STORE
                .get()
                .map(|s| {
                    let g = s.lock_safe();
                    !g.write_blocked && g.flushed_version < g.version
                })
                .unwrap_or(false);
            if !still_dirty
                || HISTORY_FLUSH_SCHEDULED
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
            {
                break;
            }
        })
        .is_err()
    {
        HISTORY_FLUSH_SCHEDULED.store(false, Ordering::SeqCst);
    }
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

const VOCAB_READONLY_ERR: &str = "生词本只读，请先备份并检查文件权限，再重启重试";

fn build_vocab_entry(
    w: &str,
    phonetic: &str,
    meaning: &str,
    lang: &str,
    tags: Vec<String>,
) -> VocabEntry {
    let now = now_unix_secs();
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
    }
}

pub fn add_vocab_if_missing(
    word: &str,
    phonetic: &str,
    meaning: &str,
    lang: &str,
    tags: Vec<String>,
) -> Result<bool, String> {
    let w = word.trim();
    if w.is_empty() {
        return Ok(false);
    }
    let key = norm_key(w);
    let mut guard = vocab_store().lock_safe();
    if guard.keys.contains(&key) {
        return Ok(false);
    }
    if guard.write_blocked {
        return Err(VOCAB_READONLY_ERR.into());
    }
    let entry = build_vocab_entry(w, phonetic, meaning, lang, tags);
    guard.entries.insert(0, entry);
    guard.keys.insert(key.clone());
    if let Err(e) = persist_vocab_entries(&guard.entries) {
        guard.entries.remove(0);
        guard.keys.remove(&key);
        return Err(e);
    }
    Ok(true)
}

pub fn toggle_vocab(
    word: &str,
    phonetic: &str,
    meaning: &str,
    lang: &str,
    tags: Vec<String>,
) -> Result<bool, String> {
    let w = word.trim();
    if w.is_empty() {
        return Err("词条不能为空".into());
    }
    let key = norm_key(w);
    let mut guard = vocab_store().lock_safe();
    if guard.write_blocked {
        return Err(VOCAB_READONLY_ERR.into());
    }
    if guard.keys.contains(&key) {
        let pos = guard.entries.iter().position(|e| norm_key(&e.word) == key);
        let removed = pos.map(|i| guard.entries.remove(i));
        guard.keys.remove(&key);
        if let Err(e) = persist_vocab_entries(&guard.entries) {
            if let (Some(i), Some(item)) = (pos, removed) {
                guard.entries.insert(i, item);
            }
            guard.keys.insert(key);
            return Err(e);
        }
        Ok(false)
    } else {
        let entry = build_vocab_entry(w, phonetic, meaning, lang, tags);
        guard.entries.insert(0, entry);
        guard.keys.insert(key.clone());
        if let Err(e) = persist_vocab_entries(&guard.entries) {
            guard.entries.remove(0);
            guard.keys.remove(&key);
            return Err(e);
        }
        Ok(true)
    }
}

pub fn delete_vocab(word: &str) -> Result<bool, String> {
    let key = norm_key(word);
    if key.is_empty() {
        return Ok(false);
    }
    let mut guard = vocab_store().lock_safe();
    if guard.write_blocked {
        return Err(VOCAB_READONLY_ERR.into());
    }
    let Some(pos) = guard.entries.iter().position(|e| norm_key(&e.word) == key) else {
        guard.keys.remove(&key);
        return Ok(false);
    };
    let removed = guard.entries.remove(pos);
    let had_key = guard.keys.remove(&key);
    if let Err(e) = persist_vocab_entries(&guard.entries) {
        guard.entries.insert(pos, removed);
        if had_key {
            guard.keys.insert(key);
        }
        return Err(e);
    }
    Ok(true)
}

pub fn bump_review(word: &str) -> Result<Option<(u32, u64)>, String> {
    let key = norm_key(word);
    if key.is_empty() {
        return Ok(None);
    }
    let mut guard = vocab_store().lock_safe();
    if guard.write_blocked {
        return Err(VOCAB_READONLY_ERR.into());
    }
    let Some(pos) = guard.entries.iter().position(|e| norm_key(&e.word) == key) else {
        return Ok(None);
    };
    let prev_count = guard.entries[pos].review_count;
    let prev_updated = guard.entries[pos].updated_at;
    let next_count = prev_count.saturating_add(1);
    let next_updated = now_unix_secs();
    guard.entries[pos].review_count = next_count;
    guard.entries[pos].updated_at = next_updated;
    if let Err(e) = persist_vocab_entries(&guard.entries) {
        guard.entries[pos].review_count = prev_count;
        guard.entries[pos].updated_at = prev_updated;
        return Err(e);
    }
    Ok(Some((next_count, next_updated)))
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

static HISTORY_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn history_epoch() -> u64 {
    HISTORY_EPOCH.load(Ordering::Acquire)
}

pub fn record_history(text: &str, summary: &str, lang: &str, epoch: u64) {
    let clean = text.trim();
    if clean.is_empty() {
        return;
    }
    {
        let mut guard = history_store().lock_safe();
        if guard.write_blocked || epoch != history_epoch() { return }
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
        guard.version = guard.version.wrapping_add(1);
    }
    schedule_history_flush();
}

/// Serialize with the background writer and publish a new epoch only after commit.
pub fn clear_history() -> Result<(), String> {
    let _flush = HISTORY_FLUSH_LOCK.lock_safe();
    let mut store = history_store().lock_safe();
    if store.write_blocked {
        return Err("历史记录文件只读，无法清空".into());
    }
    atomic_write_json(&history_path(), &Vec::<HistoryEntry>::new())
        .map_err(|e| format!("清空历史记录失败：{e}"))?;
    store.entries.clear();
    store.version = store.version.wrapping_add(1);
    store.flushed_version = store.version;
    HISTORY_EPOCH.fetch_add(1, Ordering::Release);
    Ok(())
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

    #[test]
    fn load_json_store_backs_up_corrupt_file_and_handles_missing() {
        let dir = std::env::temp_dir().join(format!(
            "hoverdict_vocab_test_{}_{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = fs::create_dir_all(&dir);
        let missing = dir.join("missing.json");
        let (list, blocked) = load_json_store::<VocabEntry>(&missing, "vocab");
        assert!(list.is_empty());
        assert!(!blocked);

        let corrupt = dir.join("vocab.json");
        fs::write(&corrupt, "{not valid json").unwrap();
        let (list2, blocked2) = load_json_store::<VocabEntry>(&corrupt, "vocab");
        assert!(list2.is_empty());
        assert!(!blocked2);
        let has_backup = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().starts_with("vocab.json.corrupt."));
        assert!(has_backup, "expected corrupt vocab backup file");
        let _ = fs::remove_dir_all(&dir);
    }
}
