//! Local, bounded trace independent of global verbose logging. Only fixed stage
//! labels are accepted: never store window titles, text, screenshots or API errors.
use crate::core::config::{cache_dir, GameCapture, GameConfig};
use std::{
    fs::OpenOptions,
    io::Write,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
pub(super) struct Trace(Option<GameCapture>);

impl Trace {
    pub fn new(cfg: &GameConfig) -> Self {
        Self((cfg.enabled && cfg.diagnostics).then_some(cfg.capture))
    }

    pub fn record(self, stage: &'static str) {
        let Some(backend) = self.0 else { return };
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = cache_dir().join("game.log");
        let rotate = path.metadata().is_ok_and(|m| m.len() >= 256 * 1024);
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .write(true)
            .append(!rotate)
            .truncate(rotate)
            .open(path)
        else {
            return;
        };
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let _ = writeln!(file, "{ms} {backend:?} {stage}");
    }
}
