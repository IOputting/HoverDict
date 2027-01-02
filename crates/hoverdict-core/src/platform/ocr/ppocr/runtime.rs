//! Dynamic ONNX Runtime initialization, PP-OCRv6 session caching, YAML config parsing,
//! and idle memory release.

use ort::session::{builder::GraphOptimizationLevel, Session};
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::core::sync::LockExt;

use super::manager::{is_runtime_installed, model_paths, runtime_lib_path};

#[derive(Debug, Clone)]
pub(super) struct DetConfig {
    pub thresh: f32,
    pub box_thresh: f32,
    pub unclip_ratio: f32,
    pub mean: [f32; 3],
    pub std: [f32; 3],
}

impl Default for DetConfig {
    fn default() -> Self {
        Self {
            thresh: 0.2,
            box_thresh: 0.4,
            unclip_ratio: 1.4,
            mean: [0.485, 0.456, 0.406],
            std: [0.229, 0.224, 0.225],
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct RecConfig {
    /// Character table mapped to CTC indices `1..=charset.len()` (index 0 is CTC blank).
    pub charset: Vec<String>,
}

pub(super) struct DetEntry {
    pub session: Session,
    pub config: DetConfig,
    pub last_used: Instant,
}

pub(super) struct RecEntry {
    pub session: Session,
    pub config: RecConfig,
    pub last_used: Instant,
}

pub(super) struct SessionStore {
    configured_threads: usize,
    det_sessions: HashMap<String, DetEntry>,
    rec_sessions: HashMap<String, RecEntry>,
}

impl SessionStore {
    fn new() -> Self {
        Self {
            configured_threads: 0,
            det_sessions: HashMap::new(),
            rec_sessions: HashMap::new(),
        }
    }

    pub(super) fn ensure_ort_initialized() -> Result<(), String> {
        static READY: Mutex<bool> = Mutex::new(false);
        let mut ready = READY.lock_safe();
        if !is_runtime_installed() {
            return Err("ONNX Runtime CPU 运行库未安装".into());
        }
        if *ready {
            return Ok(());
        }
        let lib_path = runtime_lib_path();
        let builder = ort::init_from(&lib_path)
            .map_err(|e| format!("动态加载 ONNX Runtime 失败 ({}): {e}", lib_path.display()))?;
        let _ = builder.with_name("hoverdict").commit();
        *ready = true;
        Ok(())
    }

    pub(super) fn ensure_pair(
        &mut self,
        det_model: &str,
        rec_model: &str,
        cpu_threads: u32,
    ) -> Result<(&mut DetEntry, &mut RecEntry), String> {
        Self::ensure_ort_initialized()?;
        let threads = resolve_cpu_threads(cpu_threads);
        if self.configured_threads != threads {
            self.det_sessions.clear();
            self.rec_sessions.clear();
            self.configured_threads = threads;
        }

        let now = Instant::now();
        if !self.det_sessions.contains_key(det_model) {
            let (onnx_path, yml_path) = model_paths(det_model)
                .ok_or_else(|| format!("PP-OCRv6 检测模型 {det_model} 未下载"))?;
            let yml_raw = fs::read_to_string(&yml_path)
                .map_err(|e| format!("读取检测配置失败: {e}"))?;
            let config = parse_det_yml(&yml_raw);
            let session = build_cpu_session(&onnx_path, threads)?;
            self.det_sessions.insert(
                det_model.to_string(),
                DetEntry {
                    session,
                    config,
                    last_used: now,
                },
            );
        }

        if !self.rec_sessions.contains_key(rec_model) {
            let (onnx_path, yml_path) = model_paths(rec_model)
                .ok_or_else(|| format!("PP-OCRv6 识别模型 {rec_model} 未下载"))?;
            let yml_raw = fs::read_to_string(&yml_path)
                .map_err(|e| format!("读取识别配置失败: {e}"))?;
            let config = parse_rec_yml(&yml_raw)?;
            let session = build_cpu_session(&onnx_path, threads)?;
            self.rec_sessions.insert(
                rec_model.to_string(),
                RecEntry {
                    session,
                    config,
                    last_used: now,
                },
            );
        }

        let det = self
            .det_sessions
            .get_mut(det_model)
            .ok_or_else(|| "检测模型未就绪".to_string())?;
        det.last_used = now;
        let rec = self
            .rec_sessions
            .get_mut(rec_model)
            .ok_or_else(|| "识别模型未就绪".to_string())?;
        rec.last_used = now;
        Ok((det, rec))
    }
}

static STORE: LazyLock<Mutex<SessionStore>> = LazyLock::new(|| Mutex::new(SessionStore::new()));
static IMMEDIATE_UNLOAD: AtomicBool = AtomicBool::new(false);

pub fn set_immediate_unload(enabled: bool) {
    IMMEDIATE_UNLOAD.store(enabled, Ordering::Relaxed);
}

pub(super) fn is_immediate_unload() -> bool {
    IMMEDIATE_UNLOAD.load(Ordering::Relaxed)
}

pub fn has_loaded_sessions() -> bool {
    if super::formula::has_loaded_session() {
        return true;
    }
    STORE
        .try_lock()
        .map(|s| !s.det_sessions.is_empty() || !s.rec_sessions.is_empty())
        .unwrap_or(false)
}

pub(super) fn with_session_pair_cancellable<T, F>(
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    f: F,
) -> Result<T, String>
where
    F: FnOnce(&mut DetEntry, &mut RecEntry) -> Result<T, String>,
{
    if is_cancelled() {
        return Err("已取消".into());
    }
    let mut store = STORE.lock_safe();
    if is_cancelled() {
        return Err("已取消".into());
    }
    let res = match store.ensure_pair(det_model, rec_model, cpu_threads) {
        Ok((det, rec)) => {
            if is_cancelled() {
                Err("已取消".into())
            } else {
                f(det, rec)
            }
        }
        Err(e) => Err(e),
    };
    let mut dropped_det = Vec::new();
    let mut dropped_rec = Vec::new();
    if is_immediate_unload() {
        dropped_det.extend(store.det_sessions.drain());
        dropped_rec.extend(store.rec_sessions.drain());
    } else {
        let now = Instant::now();
        if let Some(d) = store.det_sessions.get_mut(det_model) {
            d.last_used = now;
        }
        if let Some(r) = store.rec_sessions.get_mut(rec_model) {
            r.last_used = now;
        }
    }
    drop(store);
    drop(dropped_det);
    drop(dropped_rec);
    res
}

pub(super) fn resolve_cpu_threads(configured: u32) -> usize {
    if configured > 0 {
        return (configured as usize).clamp(1, 16);
    }
    let avail = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (avail / 2).clamp(2, 4)
}

pub(super) fn build_cpu_session(onnx_path: &std::path::Path, threads: usize) -> Result<Session, String> {
    Session::builder()
        .map_err(|e| format!("创建 ONNX SessionBuilder 失败: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("设置图优化级别失败: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("设置 CPU 线程数失败: {e}"))?
        .with_inter_threads(1)
        .map_err(|e| format!("设置并行线程数失败: {e}"))?
        .commit_from_file(onnx_path)
        .map_err(|e| format!("加载模型失败 ({}): {e}", onnx_path.display()))
}

/// Immediately drop all loaded ONNX sessions to reclaim memory.
pub fn unload_all_sessions() {
    super::formula::unload(0);
    unload_text_sessions();
}

pub(super) fn unload_text_sessions() {
    let mut store = STORE.lock_safe();
    if !store.det_sessions.is_empty() || !store.rec_sessions.is_empty() {
        store.det_sessions.clear();
        store.rec_sessions.clear();
        crate::core::log::info("ppocr", "unloaded all ONNX sessions");
    }
}

fn take_idle_entries<V>(
    map: &mut HashMap<String, V>,
    cutoff: Duration,
    last_used: impl Fn(&V) -> Instant,
) -> (Vec<String>, Vec<V>) {
    let expired_keys: Vec<String> = map
        .iter()
        .filter(|(_, e)| last_used(e).elapsed() >= cutoff)
        .map(|(k, _)| k.clone())
        .collect();
    let mut evicted = Vec::with_capacity(expired_keys.len());
    for k in &expired_keys {
        if let Some(v) = map.remove(k) {
            evicted.push(v);
        }
    }
    (expired_keys, evicted)
}

/// Drop individual ONNX sessions whose own `last_used` has been idle for at least `idle_secs`.
/// Uses non-blocking `try_lock` so the periodic janitor never stalls a worker thread while
/// inference is active, and drops evicted ONNX sessions outside the lock.
/// Returns `true` if at least one session was unloaded.
pub fn unload_if_idle(idle_secs: u64) -> bool {
    if idle_secs == 0 {
        return false;
    }
    let mut dropped = super::formula::unload(idle_secs);
    let cutoff = Duration::from_secs(idle_secs);
    let mut store = match STORE.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return dropped,
    };
    if store.det_sessions.is_empty() && store.rec_sessions.is_empty() {
        return dropped;
    }
    let (expired_det_keys, evicted_det) =
        take_idle_entries(&mut store.det_sessions, cutoff, |e| e.last_used);
    let (expired_rec_keys, evicted_rec) =
        take_idle_entries(&mut store.rec_sessions, cutoff, |e| e.last_used);
    drop(store);
    if !evicted_det.is_empty() || !evicted_rec.is_empty() {
        dropped = true;
        crate::core::log::info(
            "ppocr",
            &format!(
                "unloaded idle ONNX sessions det={:?} rec={:?}",
                expired_det_keys, expired_rec_keys
            ),
        );
    }
    drop(evicted_det);
    drop(evicted_rec);
    dropped
}

pub(super) fn parse_det_yml(raw: &str) -> DetConfig {
    let mut cfg = DetConfig::default();
    let mut in_mean = false;
    let mut in_std = false;
    let mut mean_vals: Vec<f32> = Vec::new();
    let mut std_vals: Vec<f32> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("thresh:") {
            if let Ok(parsed) = v.trim().parse::<f32>() {
                cfg.thresh = parsed.clamp(0.05, 0.9);
            }
            in_mean = false;
            in_std = false;
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("box_thresh:") {
            if let Ok(parsed) = v.trim().parse::<f32>() {
                cfg.box_thresh = parsed.clamp(0.1, 0.95);
            }
            in_mean = false;
            in_std = false;
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("unclip_ratio:") {
            if let Ok(parsed) = v.trim().parse::<f32>() {
                cfg.unclip_ratio = parsed.clamp(1.0, 3.0);
            }
            in_mean = false;
            in_std = false;
            continue;
        }
        if trimmed == "mean:" {
            in_mean = true;
            in_std = false;
            mean_vals.clear();
            continue;
        }
        if trimmed == "std:" {
            in_std = true;
            in_mean = false;
            std_vals.clear();
            continue;
        }
        if (in_mean || in_std) && trimmed.starts_with("- ") {
            if let Ok(parsed) = trimmed[2..].trim().parse::<f32>() {
                if in_mean {
                    mean_vals.push(parsed);
                } else {
                    std_vals.push(parsed);
                }
            }
        } else {
            in_mean = false;
            in_std = false;
        }
    }

    if mean_vals.len() == 3 {
        cfg.mean = [mean_vals[0], mean_vals[1], mean_vals[2]];
    }
    if std_vals.len() == 3 && std_vals.iter().all(|&s| s > 1e-4) {
        cfg.std = [std_vals[0], std_vals[1], std_vals[2]];
    }
    cfg
}

fn parse_yaml_scalar_token(raw_item: &str) -> String {
    let s = raw_item.trim_end_matches(['\r', '\n']);
    let s_trimmed = s.trim();
    if s_trimmed.len() >= 2 && s_trimmed.starts_with('\'') && s_trimmed.ends_with('\'') {
        return s_trimmed[1..s_trimmed.len() - 1].replace("''", "'");
    }
    if s_trimmed.len() >= 2 && s_trimmed.starts_with('"') && s_trimmed.ends_with('"') {
        let inner = &s_trimmed[1..s_trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).collect();
                        if let Ok(cp) = u32::from_str_radix(&hex, 16) {
                            if let Some(ch) = char::from_u32(cp) {
                                out.push(ch);
                            }
                        }
                    }
                    Some(other) => out.push(other),
                    None => break,
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    s_trimmed.to_string()
}

pub(super) fn parse_rec_yml(raw: &str) -> Result<RecConfig, String> {
    let mut in_dict = false;
    let mut dict_indent = 0usize;
    let mut charset: Vec<String> = Vec::with_capacity(8192);

    for line in raw.lines() {
        let clean = line.trim_end_matches('\r');
        let trimmed = clean.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = clean.len() - trimmed.len();
        if !in_dict {
            if trimmed == "character_dict:" {
                in_dict = true;
                dict_indent = indent;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- ") {
            if indent >= dict_indent {
                charset.push(parse_yaml_scalar_token(rest));
                continue;
            }
        }
        if indent <= dict_indent && !trimmed.starts_with('-') {
            break;
        }
    }

    if charset.is_empty() {
        return Err("inference.yml 中未解析到 character_dict 词表".into());
    }
    // PaddleOCR CTCLabelDecode appends a trailing space token when `use_space_char` is enabled (default).
    charset.push(" ".to_string());
    Ok(RecConfig { charset })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_det_yml_reads_ppocrv6_parameters() {
        let sample = r#"
PostProcess:
  box_thresh: 0.45
  thresh: 0.2
  unclip_ratio: 1.4
PreProcess:
  transform_ops:
  - NormalizeImage:
      mean:
      - 0.485
      - 0.456
      - 0.406
      std:
      - 0.229
      - 0.224
      - 0.225
"#;
        let cfg = parse_det_yml(sample);
        assert!((cfg.thresh - 0.2).abs() < 1e-5);
        assert!((cfg.box_thresh - 0.45).abs() < 1e-5);
        assert!((cfg.unclip_ratio - 1.4).abs() < 1e-5);
        assert!((cfg.mean[0] - 0.485).abs() < 1e-5);
        assert!((cfg.std[2] - 0.225).abs() < 1e-5);
    }

    #[test]
    fn parse_rec_yml_handles_quotes_escapes_and_space() {
        let sample = r#"
PostProcess:
  name: CTCLabelDecode
  character_dict:
  - '!'
  - '"'
  - ''''
  - "a\\b"
  - 中
  - ｋ
"#;
        let rec = parse_rec_yml(sample).unwrap();
        assert_eq!(rec.charset, vec!["!", "\"", "'", "a\\b", "中", "ｋ", " "]);
    }

    #[test]
    fn take_idle_entries_evicts_only_individually_expired_models() {
        let now = Instant::now();
        let old = now.checked_sub(Duration::from_secs(600)).unwrap_or(now);
        let fresh = now;
        let mut map = HashMap::new();
        map.insert("stale_lang".to_string(), old);
        map.insert("active_lang".to_string(), fresh);

        let (keys, vals) = take_idle_entries(&mut map, Duration::from_secs(300), |&t| t);
        if old < fresh {
            assert_eq!(keys, vec!["stale_lang".to_string()]);
            assert_eq!(vals.len(), 1);
            assert!(map.contains_key("active_lang"));
            assert!(!map.contains_key("stale_lang"));
        }
    }
}
