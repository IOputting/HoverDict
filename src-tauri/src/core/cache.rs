use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::core::config::cache_dir;
use crate::core::sync::LockExt;
use crate::services::TranslationResult;

/// Centralized cache TTL and capacity limits.
pub const TRANSLATION_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
pub const TRANSLATION_CACHE_CAP: usize = 256;
pub const TTS_CACHE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
pub const TTS_CACHE_MAX_BYTES: u64 = 50 * 1024 * 1024;
pub const TEMP_FILE_MAX_AGE: Duration = Duration::from_secs(60 * 60);
/// Automatically close the PipeWire ScreenCast session after this idle duration
/// so GNOME's screen-sharing indicator turns off when hover/OCR is not in use.
#[cfg(target_os = "linux")]
pub const PIPEWIRE_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
pub const INTERNAL_CLICK_TTL: Duration = Duration::from_secs(10);
pub const PENDING_SELECTION_TTL: Duration = Duration::from_secs(30);
pub const JANITOR_INITIAL_DELAY: Duration = Duration::from_secs(10);
pub const JANITOR_INTERVAL: Duration = Duration::from_secs(5 * 60);

struct CacheEntry<V> {
    value: V,
    inserted_at: Instant,
    last_hit_at: Instant,
}

/// Bounded in-memory cache with per-entry TTL and LRU eviction.
pub struct TtlCache<K, V> {
    map: HashMap<K, CacheEntry<V>>,
    ttl: Duration,
    cap: usize,
}

impl<K: Eq + Hash + Clone, V: Clone> TtlCache<K, V> {
    pub fn new(ttl: Duration, cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            ttl,
            cap: cap.max(1),
        }
    }

    pub fn get(&mut self, key: &K) -> Option<V> {
        let now = Instant::now();
        let expired = self
            .map
            .get(key)
            .map(|e| now.duration_since(e.inserted_at) >= self.ttl)?;
        if expired {
            self.map.remove(key);
            return None;
        }
        if let Some(entry) = self.map.get_mut(key) {
            entry.last_hit_at = now;
            return Some(entry.value.clone());
        }
        None
    }

    pub fn insert(&mut self, key: K, value: V) {
        let now = Instant::now();
        if self.map.len() >= self.cap && !self.map.contains_key(&key) {
            self.purge_expired();
            while self.map.len() >= self.cap {
                let oldest_key = self
                    .map
                    .iter()
                    .min_by_key(|(_, e)| e.last_hit_at)
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest_key {
                    self.map.remove(&k);
                } else {
                    break;
                }
            }
        }
        self.map.insert(
            key,
            CacheEntry {
                value,
                inserted_at: now,
                last_hit_at: now,
            },
        );
    }

    pub fn purge_expired(&mut self) -> usize {
        let now = Instant::now();
        let before = self.map.len();
        self.map
            .retain(|_, e| now.duration_since(e.inserted_at) < self.ttl);
        before - self.map.len()
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

/// Remove stale or oversized cached TTS audio files from `cache_dir()/tts`.
pub fn purge_tts_disk_cache() {
    let tts_dir = cache_dir().join("tts");
    let Ok(entries) = std::fs::read_dir(&tts_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut kept: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let age = now.duration_since(mtime).unwrap_or_default();

        // Remove stale partial downloads older than 10 minutes
        let is_part = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e == "part")
            .unwrap_or(false);
        if is_part && age > Duration::from_secs(600) {
            let _ = std::fs::remove_file(&path);
            continue;
        }

        if age > TTS_CACHE_MAX_AGE {
            let _ = std::fs::remove_file(&path);
            continue;
        }

        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        kept.push((path, mtime, len));
    }

    if total_bytes > TTS_CACHE_MAX_BYTES {
        // Evict oldest files first until within budget
        kept.sort_by_key(|(_, mtime, _)| *mtime);
        for (path, _, len) in kept {
            if total_bytes <= TTS_CACHE_MAX_BYTES {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total_bytes = total_bytes.saturating_sub(len);
            }
        }
    }
}

/// Persistent disk-backed LRU cache for hover-lookup word translations (used when `keep_hover_cache` is enabled).
struct HoverWordStore {
    entries: HashMap<String, (TranslationResult, u64)>,
    seq: u64,
    dirty: bool,
}

static HOVER_WORD_CACHE: OnceLock<Mutex<HoverWordStore>> = OnceLock::new();
static HOVER_FLUSH_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn hover_cache_path() -> PathBuf {
    cache_dir().join("hover_words.json")
}

fn hover_cache_key(service_id: &str, target_lang: &str, word: &str) -> String {
    format!("{service_id}\t{target_lang}\t{}", word.trim().to_lowercase())
}

fn hover_word_store() -> &'static Mutex<HoverWordStore> {
    HOVER_WORD_CACHE.get_or_init(|| {
        let map = std::fs::read_to_string(hover_cache_path())
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, TranslationResult>>(&s).ok())
            .unwrap_or_default();
        let mut seq = 0u64;
        let entries = map
            .into_iter()
            .map(|(k, v)| {
                seq = seq.saturating_add(1);
                (k, (v, seq))
            })
            .collect();
        Mutex::new(HoverWordStore {
            entries,
            seq,
            dirty: false,
        })
    })
}

const HOVER_WORD_CACHE_CAP: usize = 20000;

pub fn get_hover_word_cache(
    service_id: &str,
    target_lang: &str,
    word: &str,
) -> Option<TranslationResult> {
    let key = hover_cache_key(service_id, target_lang, word);
    let mut guard = hover_word_store().lock_safe();
    let next_seq = guard.seq.saturating_add(1);
    if let Some((res, last_hit)) = guard.entries.get_mut(&key) {
        *last_hit = next_seq;
        let cloned = res.clone();
        guard.seq = next_seq;
        return Some(cloned);
    }
    None
}

pub fn flush_hover_word_cache() {
    let Some(store) = HOVER_WORD_CACHE.get() else {
        return;
    };
    let snapshot: Option<HashMap<String, TranslationResult>> = {
        let mut guard = store.lock_safe();
        if !guard.dirty {
            None
        } else {
            guard.dirty = false;
            Some(
                guard
                    .entries
                    .iter()
                    .map(|(k, (v, _))| (k.clone(), v.clone()))
                    .collect(),
            )
        }
    };
    if let Some(map) = snapshot {
        if let Ok(json) = serde_json::to_string(&map) {
            let path = hover_cache_path();
            let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
            if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
}

fn schedule_hover_cache_flush() {
    use std::sync::atomic::Ordering;
    let gen = HOVER_FLUSH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = std::thread::Builder::new()
        .name("hoverdict-cache-flush".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            if HOVER_FLUSH_GEN.load(Ordering::SeqCst) == gen {
                flush_hover_word_cache();
            }
        });
}

pub fn put_hover_word_cache(
    service_id: &str,
    target_lang: &str,
    word: &str,
    res: &TranslationResult,
) {
    let key = hover_cache_key(service_id, target_lang, word);
    {
        let mut guard = hover_word_store().lock_safe();
        if guard.entries.len() >= HOVER_WORD_CACHE_CAP && !guard.entries.contains_key(&key) {
            if let Some(evict_key) = guard
                .entries
                .iter()
                .min_by_key(|(_, (_, last_hit))| *last_hit)
                .map(|(k, _)| k.clone())
            {
                guard.entries.remove(&evict_key);
            }
        }
        let mut stored = res.clone();
        stored.timing_ms = 0;
        stored.is_streaming = false;
        stored.is_finished = true;
        guard.seq = guard.seq.saturating_add(1);
        let seq = guard.seq;
        guard.entries.insert(key, (stored, seq));
        guard.dirty = true;
    }
    schedule_hover_cache_flush();
}

/// Remove leftover temporary files created by HoverDict (`hd_*`) older than `TEMP_FILE_MAX_AGE`.
pub fn purge_temp_files() {
    let tmp_dir = std::env::temp_dir();
    let Ok(entries) = std::fs::read_dir(&tmp_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("hd_") {
            continue;
        }
        if !path.is_file() {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if now.duration_since(mtime).unwrap_or_default() > TEMP_FILE_MAX_AGE {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_cache_expires_entries() {
        let mut c = TtlCache::new(Duration::from_millis(20), 4);
        c.insert("a".to_string(), 1);
        assert_eq!(c.get(&"a".to_string()), Some(1));
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(c.get(&"a".to_string()), None);
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn ttl_cache_evicts_lru_at_capacity() {
        let mut c = TtlCache::new(Duration::from_secs(60), 2);
        c.insert("a".to_string(), 1);
        std::thread::sleep(Duration::from_millis(5));
        c.insert("b".to_string(), 2);
        std::thread::sleep(Duration::from_millis(5));
        // Touch "a" so "b" becomes LRU
        assert_eq!(c.get(&"a".to_string()), Some(1));
        c.insert("c".to_string(), 3);
        assert_eq!(c.get(&"a".to_string()), Some(1));
        assert_eq!(c.get(&"b".to_string()), None);
        assert_eq!(c.get(&"c".to_string()), Some(3));
    }

    #[test]
    fn ttl_cache_purge_and_clear() {
        let mut c = TtlCache::new(Duration::from_millis(15), 4);
        c.insert("x".to_string(), 10);
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(c.purge_expired(), 1);
        assert_eq!(c.len(), 0);

        c.insert("y".to_string(), 20);
        c.clear();
        assert_eq!(c.len(), 0);
    }
}
