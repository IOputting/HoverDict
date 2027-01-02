use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::core::config::cache_dir;
use crate::core::sync::LockExt;
use crate::services::TranslationResult;

/// Centralized cache TTL and capacity limits.
pub const TRANSLATION_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
pub const TRANSLATION_CACHE_CAP: usize = 256;
pub const TRANSLATION_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;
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
    bytes: usize,
    inserted_at: Instant,
    last_hit_at: Instant,
}

/// Bounded in-memory cache with per-entry TTL, item cap, optional total byte budget, and LRU eviction.
pub struct TtlCache<K, V> {
    map: HashMap<K, CacheEntry<V>>,
    ttl: Duration,
    cap: usize,
    max_bytes: usize,
    total_bytes: usize,
}

impl<K: Eq + Hash + Clone, V: Clone> TtlCache<K, V> {
    pub fn new(ttl: Duration, cap: usize) -> Self {
        Self::with_max_bytes(ttl, cap, usize::MAX)
    }

    pub fn with_max_bytes(ttl: Duration, cap: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            ttl,
            cap: cap.max(1),
            max_bytes: max_bytes.max(1),
            total_bytes: 0,
        }
    }

    pub fn remove(&mut self, key: &K) -> bool {
        if let Some(old) = self.map.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            true
        } else {
            false
        }
    }

    pub fn get(&mut self, key: &K) -> Option<V> {
        let now = Instant::now();
        let expired = self
            .map
            .get(key)
            .map(|e| now.duration_since(e.inserted_at) >= self.ttl)?;
        if expired {
            if let Some(old) = self.map.remove(key) {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            }
            return None;
        }
        if let Some(entry) = self.map.get_mut(key) {
            entry.last_hit_at = now;
            return Some(entry.value.clone());
        }
        None
    }

    pub fn insert(&mut self, key: K, value: V) {
        self.insert_weighted(key, value, 0);
    }

    pub fn insert_weighted(&mut self, key: K, value: V, bytes: usize) {
        if bytes > self.max_bytes {
            return;
        }
        let now = Instant::now();
        if let Some(old) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        if self.map.len() >= self.cap || self.total_bytes.saturating_add(bytes) > self.max_bytes {
            self.purge_expired();
            while !self.map.is_empty()
                && (self.map.len() >= self.cap
                    || self.total_bytes.saturating_add(bytes) > self.max_bytes)
            {
                let oldest_key = self
                    .map
                    .iter()
                    .min_by_key(|(_, e)| e.last_hit_at)
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest_key {
                    if let Some(old) = self.map.remove(&k) {
                        self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
                    }
                } else {
                    break;
                }
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.map.insert(
            key,
            CacheEntry {
                value,
                bytes,
                inserted_at: now,
                last_hit_at: now,
            },
        );
    }

    pub fn purge_expired(&mut self) -> usize {
        let now = Instant::now();
        let before = self.map.len();
        let mut removed_bytes = 0usize;
        self.map.retain(|_, e| {
            let keep = now.duration_since(e.inserted_at) < self.ttl;
            if !keep {
                removed_bytes = removed_bytes.saturating_add(e.bytes);
            }
            keep
        });
        self.total_bytes = self.total_bytes.saturating_sub(removed_bytes);
        before - self.map.len()
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.total_bytes = 0;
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

/// Unified hover lookup meaning check shared across live responses, fallback decisions,
/// spell-correction retries, and disk/memory cache validation.
pub fn hover_result_has_valid_meaning(
    word: &str,
    target_lang: &str,
    res: &TranslationResult,
) -> bool {
    if res.error.is_some() {
        return false;
    }
    let has_valid_parts = res
        .parts
        .iter()
        .any(|p| p.means.iter().any(|m| !m.trim().is_empty()));
    if has_valid_parts {
        return true;
    }
    let trimmed = res.translated_text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let detected = crate::core::lang::detect_language(word);
    let src_base = detected.split('-').next().unwrap_or(detected);
    let tgt_base = target_lang.split('-').next().unwrap_or(target_lang);
    let is_cross_lang = !tgt_base.eq_ignore_ascii_case("auto")
        && !src_base.eq_ignore_ascii_case(tgt_base);
    !(is_cross_lang && trimmed.eq_ignore_ascii_case(word.trim()))
}

// The shard assignment is part of the v2 disk format. Keep it stable across processes.
const SHARDS: usize = 32;
const SHARD_CAP: usize = 20_000 / SHARDS;
const SHARD_BYTES: usize = 1024 * 1024;
const HOVER_TTL: u64 = 30 * 24 * 3600;

fn shard_id(key: &str) -> usize {
    let hash = key.bytes().fold(0x811c9dc5_u32, |h, b| (h ^ b as u32).wrapping_mul(0x01000193));
    hash as usize % SHARDS
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
}

struct HoverEntry {
    value: Arc<TranslationResult>,
    rank: u64,
    created: u64,
    bytes: usize,
}

#[derive(Default)]
struct HoverShard {
    entries: HashMap<Arc<str>, HoverEntry>,
    order: std::collections::BTreeSet<(u64, Arc<str>)>,
    seq: u64,
    bytes: usize,
    dirty: bool,
}

type Snapshot = Vec<(Arc<str>, u64, u64, Arc<TranslationResult>)>;
type DiskRow = (String, u64, u64, TranslationResult);

impl HoverShard {
    fn remove(&mut self, key: &str) {
        if let Some((stored_key, old)) = self.entries.remove_entry(key) {
            self.order.remove(&(old.rank, stored_key));
            self.bytes -= old.bytes;
            self.dirty = true;
        }
    }

    fn insert(&mut self, key: String, value: TranslationResult, created: u64, bytes: usize) {
        if bytes > SHARD_BYTES - 2 { return; }
        self.remove(&key);
        while self.entries.len() >= SHARD_CAP || self.bytes + bytes + 2 > SHARD_BYTES {
            let Some((_, oldest)) = self.order.first().cloned() else { break };
            self.remove(&oldest);
        }
        self.seq += 1;
        let arc_key: Arc<str> = Arc::from(key);
        self.order.insert((self.seq, Arc::clone(&arc_key)));
        self.entries.insert(arc_key, HoverEntry { value: Arc::new(value), rank: self.seq, created, bytes });
        self.bytes += bytes;
        self.dirty = true;
    }

    fn touch(&mut self, key: &str) -> Option<Arc<TranslationResult>> {
        let (stored_key, entry) = self.entries.get_key_value(key)?;
        let stored_key = Arc::clone(stored_key);
        let old_rank = entry.rank;
        self.order.remove(&(old_rank, Arc::clone(&stored_key)));
        self.seq += 1;
        let new_rank = self.seq;
        let entry_mut = self.entries.get_mut(key)?;
        entry_mut.rank = new_rank;
        let val = Arc::clone(&entry_mut.value);
        self.order.insert((new_rank, stored_key));
        // Do not mark dirty on read-only LRU hits; rank is persisted on the next write.
        Some(val)
    }

    fn purge_expired(&mut self, now: u64) -> bool {
        let expired_keys: Vec<Arc<str>> = self
            .entries
            .iter()
            .filter(|(_, row)| now.saturating_sub(row.created) >= HOVER_TTL)
            .map(|(k, _)| Arc::clone(k))
            .collect();
        if expired_keys.is_empty() {
            return false;
        }
        for key in expired_keys {
            self.remove(&key);
        }
        true
    }

    fn snapshot(&mut self) -> Option<Snapshot> {
        if !std::mem::take(&mut self.dirty) { return None; }
        Some(self.entries.iter().map(|(key, row)| {
            (Arc::clone(key), row.rank, row.created, Arc::clone(&row.value))
        }).collect())
    }

    fn restore(&mut self, mut rows: Vec<DiskRow>, index: usize, now: u64) {
        rows.sort_unstable_by_key(|row| row.1);
        for (key, _, created, value) in rows {
            if shard_id(&key) != index || created > now || now - created >= HOVER_TTL { continue; }
            let bytes = entry_size(&key, &value);
            self.insert(key, value, created, bytes);
        }
        self.dirty = false;
    }
}

struct CountingWriter(usize);

impl std::io::Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn entry_size(key: &str, value: &TranslationResult) -> usize {
    // Include separators and the maximum decimal width of both counters without allocating.
    let mut counter = CountingWriter(0);
    serde_json::to_writer(&mut counter, &(key, u64::MAX, u64::MAX, value))
        .map_or(usize::MAX, |()| counter.0.saturating_add(1))
}

fn encode_snapshot(rows: &Snapshot) -> Option<Vec<u8>> {
    let refs: Vec<_> = rows.iter().map(|(k, r, t, v)| (k.as_ref(), r, t, v.as_ref())).collect();
    serde_json::to_vec(&refs).ok().filter(|b| b.len() <= SHARD_BYTES)
}

struct HoverWordStore {
    shards: [Option<HoverShard>; SHARDS],
}

impl Default for HoverWordStore {
    fn default() -> Self {
        Self {
            shards: [const { None }; SHARDS],
        }
    }
}

impl HoverWordStore {
    fn dirty(&self) -> bool {
        self.shards.iter().any(|s| s.as_ref().is_some_and(|sh| sh.dirty))
    }
}

fn load_shard_from_disk(index: usize) -> HoverShard {
    let mut shard = HoverShard::default();
    if let Some(rows) = read_bounded(&shard_path(index), SHARD_BYTES)
        .and_then(|raw| serde_json::from_slice::<Vec<DiskRow>>(&raw).ok())
    {
        shard.restore(rows, index, now_secs());
    }
    shard
}

fn ensure_shard_loaded(store: &Mutex<HoverWordStore>, index: usize) {
    let already_loaded = store.lock_safe().shards[index].is_some();
    if already_loaded {
        return;
    }
    let loaded = load_shard_from_disk(index);
    let mut guard = store.lock_safe();
    guard.shards[index].get_or_insert(loaded);
}


static HOVER_WORD_CACHE: OnceLock<Mutex<HoverWordStore>> = OnceLock::new();
static HOVER_FLUSH_SCHEDULED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn hover_cache_path() -> PathBuf {
    cache_dir().join("hover_words.json")
}

fn hover_cache_key(service_id: &str, config_fp: u64, target_lang: &str, word: &str) -> String {
    format!(
        "{service_id}\t{config_fp:016x}\t{target_lang}\t{}",
        word.trim().to_lowercase()
    )
}

pub fn prewarm_hover_word_cache() {
    let _ = hover_word_store();
}

fn shard_path(index: usize) -> PathBuf {
    cache_dir().join(format!("hover_words.v2-{index:02}.json"))
}

fn read_bounded(path: &std::path::Path, max: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    std::fs::File::open(path).ok()?.take(max as u64 + 1).read_to_end(&mut data).ok()?;
    (data.len() <= max).then_some(data)
}

fn hover_word_store() -> &'static Mutex<HoverWordStore> {
    HOVER_WORD_CACHE.get_or_init(|| {
        let mut store = HoverWordStore::default();
        // Only migrate legacy single-file cache if no v2 shards exist yet.
        // Otherwise v2 shards are loaded lazily per-shard on first access.
        if !(0..SHARDS).any(|i| shard_path(i).exists()) {
            if let Some(legacy) = read_bounded(&hover_cache_path(), SHARDS * SHARD_BYTES)
                .and_then(|raw| serde_json::from_slice::<HashMap<String, TranslationResult>>(&raw).ok())
            {
                let now = now_secs();
                for (key, value) in legacy {
                    let bytes = entry_size(&key, &value);
                    let idx = shard_id(&key);
                    store.shards[idx]
                        .get_or_insert_default()
                        .insert(key, value, now, bytes);
                }
            }
        }
        Mutex::new(store)
    })
}

/// Fast non-blocking probe for an already-loaded hover cache shard.
/// Returns `None` if the store or target shard has not been loaded from disk yet.
fn try_get_hover_word_cache_loaded(
    service_id: &str,
    config_fp: u64,
    target_lang: &str,
    word: &str,
) -> Option<Option<TranslationResult>> {
    let store = HOVER_WORD_CACHE.get()?;
    let key = hover_cache_key(service_id, config_fp, target_lang, word);
    let idx = shard_id(&key);
    let mut needs_flush = false;
    let value = {
        let mut guard = store.lock_safe();
        let shard = guard.shards[idx].as_mut()?;
        match shard.entries.get(key.as_str()) {
            None => None,
            Some(row) => {
                if now_secs().saturating_sub(row.created) >= HOVER_TTL
                    || row.value.service_id != service_id
                    || !hover_result_has_valid_meaning(word, target_lang, &row.value)
                {
                    shard.remove(&key);
                    needs_flush = true;
                    None
                } else {
                    shard.touch(&key)
                }
            }
        }
    };
    if needs_flush {
        schedule_hover_cache_flush();
    }
    Some(value.as_deref().cloned())
}

/// Async hover persistent cache lookup: hits warm in-memory shards directly with zero thread
/// handoff, and offloads cold store/shard disk reads onto Tokio's blocking pool so worker
/// threads never stall on JSON parsing or legacy cache migration.
pub async fn get_hover_word_cache_async(
    service_id: &str,
    config_fp: u64,
    target_lang: &str,
    word: &str,
) -> Option<TranslationResult> {
    if let Some(hit) = try_get_hover_word_cache_loaded(service_id, config_fp, target_lang, word) {
        return hit;
    }
    let sid = service_id.to_string();
    let tgt = target_lang.to_string();
    let w = word.to_string();
    tokio::task::spawn_blocking(move || get_hover_word_cache(&sid, config_fp, &tgt, &w))
        .await
        .ok()
        .flatten()
}

pub fn get_hover_word_cache(
    service_id: &str,
    config_fp: u64,
    target_lang: &str,
    word: &str,
) -> Option<TranslationResult> {
    let key = hover_cache_key(service_id, config_fp, target_lang, word);
    let idx = shard_id(&key);
    let store = hover_word_store();
    ensure_shard_loaded(store, idx);
    let mut needs_flush = false;
    let value = {
        let mut guard = store.lock_safe();
        let shard = guard.shards[idx].as_mut()?;
        let row = shard.entries.get(key.as_str())?;
        if now_secs().saturating_sub(row.created) >= HOVER_TTL
            || row.value.service_id != service_id
            || !hover_result_has_valid_meaning(word, target_lang, &row.value)
        {
            shard.remove(&key);
            needs_flush = true;
            None
        } else {
            shard.touch(&key)
        }
    };
    if needs_flush {
        schedule_hover_cache_flush();
    }
    value.as_deref().cloned()
}

pub fn purge_expired_hover_cache() {
    let Some(store) = HOVER_WORD_CACHE.get() else {
        return;
    };
    let now = now_secs();
    let mut any_dirty = false;
    {
        let mut guard = store.lock_safe();
        for shard in guard.shards.iter_mut().flatten() {
            if shard.purge_expired(now) {
                any_dirty = true;
            }
        }
    }
    if any_dirty {
        schedule_hover_cache_flush();
    }
}

pub fn unload_hover_word_cache() {
    let Some(store) = HOVER_WORD_CACHE.get() else {
        return;
    };
    flush_hover_word_cache();
    let mut guard = store.lock_safe();
    for slot in &mut guard.shards {
        if slot.as_ref().is_some_and(|s| !s.dirty) {
            *slot = None;
        }
    }
}

static HOVER_FLUSH_LOCK: Mutex<()> = Mutex::new(());

pub fn flush_hover_word_cache() {
    let Some(store) = HOVER_WORD_CACHE.get() else {
        return;
    };
    let _flush_guard = HOVER_FLUSH_LOCK.lock_safe();
    for index in 0..SHARDS {
        let Some(rows) = store
            .lock_safe()
            .shards[index]
            .as_mut()
            .and_then(|s| s.snapshot())
        else {
            continue;
        };
        let ok = encode_snapshot(&rows).is_some_and(|json| {
            crate::core::config::atomic_write_bytes(&shard_path(index), &json, false).is_ok()
        });
        // A concurrent mutation sets dirty again, even if this write succeeds.
        if !ok {
            if let Some(shard) = store.lock_safe().shards[index].as_mut() {
                shard.dirty = true;
            }
        }
    }
}

fn schedule_hover_cache_flush() {
    use std::sync::atomic::Ordering;
    if HOVER_FLUSH_SCHEDULED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    if std::thread::Builder::new()
        .name("hoverdict-cache-flush".into())
        .spawn(move || {
            let mut delay = 5;
            loop {
                std::thread::sleep(Duration::from_secs(delay));
                flush_hover_word_cache();
                let Some(store) = HOVER_WORD_CACHE.get() else { break };
                let guard = store.lock_safe();
                if !guard.dirty() {
                    // Release the scheduler flag under the same lock that guards mutations.
                    HOVER_FLUSH_SCHEDULED.store(false, Ordering::SeqCst);
                    return;
                }
                delay = (delay * 2).min(300);
            }
            HOVER_FLUSH_SCHEDULED.store(false, Ordering::SeqCst);
        })
        .is_err()
    {
        HOVER_FLUSH_SCHEDULED.store(false, Ordering::SeqCst);
    }
}

pub fn put_hover_word_cache(
    service_id: &str,
    config_fp: u64,
    target_lang: &str,
    word: &str,
    res: &TranslationResult,
) {
    if res.service_id != service_id || !hover_result_has_valid_meaning(word, target_lang, res) {
        return;
    }
    let key = hover_cache_key(service_id, config_fp, target_lang, word);
    let mut stored = res.clone();
    stored.timing_ms = 0;
    stored.is_streaming = false;
    stored.is_finished = true;
    let bytes = entry_size(&key, &stored);
    let idx = shard_id(&key);
    let store = hover_word_store();
    ensure_shard_loaded(store, idx);
    if let Some(shard) = store.lock_safe().shards[idx].as_mut() {
        shard.insert(key, stored, now_secs(), bytes);
    }
    schedule_hover_cache_flush();
}

#[test]
fn hover_shards_restore_heat_expire_and_bound_writes() {
    let mut shard = HoverShard::default();
    let value = crate::services::empty_result("youdao", "sample", "zh-CN");
    let keys: Vec<_> = (0..).map(|n| n.to_string()).filter(|k| shard_id(k) == 0)
        .take(SHARD_CAP + 1).collect();
    for key in &keys[..SHARD_CAP] {
        shard.insert(key.clone(), value.clone(), 10, entry_size(key, &value));
    }
    shard.touch(&keys[0]).unwrap();
    let bytes = encode_snapshot(&shard.snapshot().unwrap()).unwrap();
    assert!(shard.snapshot().is_none());
    let mut loaded = HoverShard::default();
    loaded.restore(serde_json::from_slice(&bytes).unwrap(), 0, 11);
    loaded.insert(keys[SHARD_CAP].clone(), value.clone(), 11, entry_size(&keys[SHARD_CAP], &value));
    assert!(loaded.entries.contains_key(keys[0].as_str()));
    assert!(!loaded.entries.contains_key(keys[1].as_str()));
    loaded.insert("huge".into(), value, 11, SHARD_BYTES);
    assert!(!loaded.entries.contains_key("huge"));
    let mut expired = HoverShard::default();
    expired.restore(serde_json::from_slice(&bytes).unwrap(), 0, 10 + HOVER_TTL);
    assert!(expired.entries.is_empty());
}

/// Resolve and verify HoverDict's private temporary directory.
/// Refuses symlinks or directories owned by another user so cleanup can never touch
/// foreign files in the shared system temp directory.
pub fn app_temp_dir() -> std::io::Result<PathBuf> {
    let base = {
        #[cfg(unix)]
        {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .filter(|p| {
                    std::fs::symlink_metadata(p)
                        .map(|m| m.is_dir() && !m.file_type().is_symlink())
                        .unwrap_or(false)
                })
                .map(|p| p.join("hoverdict-tmp"))
                .unwrap_or_else(|| {
                    std::env::temp_dir()
                        .join(format!("hoverdict-tmp-{}", unsafe { libc::getuid() }))
                })
        }
        #[cfg(not(unix))]
        {
            std::env::temp_dir().join("hoverdict-tmp")
        }
    };
    ensure_private_temp_dir(&base)?;
    Ok(base)
}

fn ensure_private_temp_dir(dir: &std::path::Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "temp dir is not a regular directory",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.uid() != unsafe { libc::getuid() } {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "temp dir is owned by another user",
                    ));
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700).recursive(false);
                if let Err(create_err) = builder.create(dir) {
                    if create_err.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(create_err);
                    }
                }
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir_all(dir)?;
            }
            // Re-verify after creation to guard against TOCTOU symlink swaps.
            let meta = std::fs::symlink_metadata(dir)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "temp dir replaced during creation",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.uid() != unsafe { libc::getuid() } {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "temp dir owned by another user",
                    ));
                }
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Allocate a unique file path inside HoverDict's private temporary directory.
pub fn create_owned_temp_path(prefix: &str, ext: &str) -> std::io::Result<PathBuf> {
    let dir = app_temp_dir()?;
    let clean_ext = ext.trim_start_matches('.');
    Ok(dir.join(format!(
        "{prefix}_{}.{clean_ext}",
        uuid::Uuid::new_v4().simple()
    )))
}

const OWNED_TEMP_PREFIXES: &[&str] = &["hd_ocr_", "hd_hov_", "hd_macocr_", "hd_macblk_", "hd_mactext_"];

fn purge_temp_files_in(dir: &std::path::Path, max_age: Duration) {
    if ensure_private_temp_dir(dir).is_err() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !OWNED_TEMP_PREFIXES.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.uid() != unsafe { libc::getuid() } {
                continue;
            }
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if now.duration_since(mtime).unwrap_or_default() > max_age {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Remove leftover temporary files inside HoverDict's private temp directory older than
/// `TEMP_FILE_MAX_AGE`. Never scans the shared system temp directory.
pub fn purge_temp_files() {
    if let Ok(dir) = app_temp_dir() {
        purge_temp_files_in(&dir, TEMP_FILE_MAX_AGE);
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
    fn purge_temp_files_only_removes_owned_expired_files_and_skips_foreign_or_symlinks() {
        let root = std::env::temp_dir().join(format!(
            "hoverdict_purge_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let owned_old = root.join("hd_ocr_old.png");
        let foreign_hd = root.join("hd_other_app.png");
        let normal_img = root.join("screenshot.png");
        let target_file = root.join("target_do_not_delete.png");
        std::fs::write(&owned_old, b"old").unwrap();
        std::fs::write(&foreign_hd, b"other").unwrap();
        std::fs::write(&normal_img, b"img").unwrap();
        std::fs::write(&target_file, b"target").unwrap();

        #[cfg(unix)]
        let symlink_path = {
            let link = root.join("hd_ocr_link.png");
            std::os::unix::fs::symlink(&target_file, &link).unwrap();
            link
        };

        std::thread::sleep(Duration::from_millis(25));
        purge_temp_files_in(&root, Duration::from_millis(5));

        assert!(!owned_old.exists(), "expired owned temp file should be removed");
        assert!(foreign_hd.exists(), "foreign hd_* file must never be deleted");
        assert!(normal_img.exists(), "regular user file must never be deleted");
        assert!(target_file.exists(), "symlink target must never be deleted");
        #[cfg(unix)]
        assert!(
            std::fs::symlink_metadata(&symlink_path).is_ok(),
            "symlink inside temp dir must not be followed or deleted"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn purge_temp_files_aborts_if_dir_is_symlink() {
        let real_dir = std::env::temp_dir().join(format!(
            "hoverdict_real_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let link_dir = std::env::temp_dir().join(format!(
            "hoverdict_link_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&real_dir).unwrap();
        let file = real_dir.join("hd_ocr_keep.png");
        std::fs::write(&file, b"keep").unwrap();
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        std::thread::sleep(Duration::from_millis(20));
        purge_temp_files_in(&link_dir, Duration::from_millis(5));
        assert!(file.exists(), "must abort cleanup when dir is a symlink");

        let _ = std::fs::remove_file(&link_dir);
        let _ = std::fs::remove_dir_all(&real_dir);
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

    #[test]
    fn ttl_cache_respects_byte_budget_and_skips_oversized_entries() {
        let mut c = TtlCache::with_max_bytes(Duration::from_secs(60), 16, 100);
        c.insert_weighted("a".to_string(), 1, 60);
        c.insert_weighted("b".to_string(), 2, 40);
        assert_eq!(c.len(), 2);
        // Oversized single entry must be skipped without evicting existing entries.
        c.insert_weighted("huge".to_string(), 99, 150);
        assert_eq!(c.len(), 2);
        assert_eq!(c.get(&"a".to_string()), Some(1));
        // Inserting "c" (50B) evicts LRU ("b") so total_bytes stays <= 100.
        std::thread::sleep(Duration::from_millis(2));
        let _ = c.get(&"a".to_string());
        c.insert_weighted("c".to_string(), 3, 40);
        assert_eq!(c.get(&"a".to_string()), Some(1));
        assert_eq!(c.get(&"b".to_string()), None);
        assert_eq!(c.get(&"c".to_string()), Some(3));
    }

    #[test]
    fn hover_result_validity_rejects_cross_lang_echo_and_keeps_valid_parts() {
        let mut echo = crate::services::empty_result("youdao", "type-comptexity", "zh-CN");
        echo.translated_text = "type-comptexity".into();
        assert!(!hover_result_has_valid_meaning("type-comptexity", "zh-CN", &echo));

        let mut with_parts = crate::services::empty_result("bing_dict", "offer", "zh-CN");
        with_parts.translated_text = "offer".into();
        with_parts.parts.push(crate::services::WordPart {
            pos: "n.".into(),
            means: vec!["报价".into()],
        });
        assert!(hover_result_has_valid_meaning("offer", "zh-CN", &with_parts));

        let mut empty_parts = crate::services::empty_result("bing_dict", "offer", "zh-CN");
        empty_parts.parts.push(crate::services::WordPart {
            pos: "n.".into(),
            means: vec!["   ".into()],
        });
        assert!(!hover_result_has_valid_meaning("offer", "zh-CN", &empty_parts));

        let mut valid_zh = crate::services::empty_result("youdao", "offer", "zh-CN");
        valid_zh.translated_text = "提供".into();
        assert!(hover_result_has_valid_meaning("offer", "zh-CN", &valid_zh));
    }

    #[test]
    fn hover_cache_key_separates_service_config_fingerprints() {
        let k1 = hover_cache_key("openai", 0x1111, "zh-CN", "Hello");
        let k2 = hover_cache_key("openai", 0x2222, "zh-CN", "Hello");
        let k3 = hover_cache_key("openai", 0x1111, "zh-CN", " hello ");
        assert_ne!(k1, k2);
        assert_eq!(k1, k3);
    }
}
