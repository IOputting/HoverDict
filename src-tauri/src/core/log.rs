use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::config::cache_dir;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

static ENABLED: AtomicBool = AtomicBool::new(false);
static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::SeqCst);
}

pub fn log_path() -> PathBuf {
    cache_dir().join("hoverdict.log")
}

pub fn clear_log() -> Result<(), String> {
    let _g = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = log_path();
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("清空日志失败: {e}"))?;
    }
    Ok(())
}

fn write_line(level: &str, tag: &str, msg: &str, force: bool) {
    if !force && !ENABLED.load(Ordering::SeqCst) {
        return;
    }
    let _g = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = fs::remove_file(&path);
        }
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let clean = msg.replace(['\r', '\n'], " ");
        let _ = writeln!(f, "[{ts}] [{level}] [{tag}] {clean}");
    }
}

pub fn info(tag: &str, msg: &str) {
    write_line("INFO", tag, msg, false);
}

pub fn warn(tag: &str, msg: &str) {
    write_line("WARN", tag, msg, false);
}

/// Always write critical errors / panic reports even when debug logging is disabled.
pub fn error(tag: &str, msg: &str) {
    write_line("ERROR", tag, msg, true);
}
