//! Last line of defence before desktop snipping, including shortcuts dispatched
//! while a game is changing windows or the foreground PID can't be queried.
use super::{active, diagnostics::Trace, foreground, GameConfig};
use crate::state::AppState;
use std::sync::{Arc, OnceLock, Weak};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    },
};

static STATE: OnceLock<Weak<AppState>> = OnceLock::new();

pub(super) fn init(state: &Arc<AppState>) {
    let _ = STATE.set(Arc::downgrade(state));
}

fn listed_process(game: &GameConfig) -> Option<bool> {
    // Enumerate names only, on OCR requests, never in the low level input hooks.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut item: PROCESSENTRY32W = std::mem::zeroed();
        item.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(handle, &mut item);
        let result = loop {
            if more == 0 {
                break (GetLastError() == ERROR_NO_MORE_FILES).then_some(false);
            }
            let len = item
                .szExeFile
                .iter()
                .position(|u| *u == 0)
                .unwrap_or(item.szExeFile.len());
            let name = String::from_utf16_lossy(&item.szExeFile[..len]).to_lowercase();
            if game.matches(name.strip_suffix(".exe").unwrap_or(&name)) {
                break Some(true);
            }
            more = Process32NextW(handle, &mut item);
        };
        CloseHandle(handle);
        result
    }
}

fn block(game: &GameConfig, running: impl FnOnce() -> Option<bool>) -> bool {
    game.enabled
        && game.strict_ocr
        && game
            .processes
            .split([',', '，', ';', '；', '\n'])
            .any(|s| !s.trim().is_empty())
        && running() != Some(false)
}

pub(crate) fn desktop_blocked() -> bool {
    let Some(state) = STATE.get().and_then(Weak::upgrade) else {
        return false;
    };
    let cfg = state.config_snapshot();
    let game = &cfg.game;
    if !game.enabled {
        return false;
    }
    let before = foreground();
    let denied = active()
        || crate::platform::active_app_name().is_some_and(|s| game.matches(&s))
        || block(game, || listed_process(game))
        || before != foreground();
    if denied {
        Trace::new(game).record("guard.desktop_snip_blocked");
    }
    denied
}

#[test]
fn strict_guard_is_lazy_and_fails_closed_during_game_or_uncertainty() {
    let mut cfg = GameConfig::default();
    assert!(!block(&cfg, || panic!("no probe when disabled")));
    cfg.enabled = true;
    assert!(block(&cfg, || Some(true)));
    assert!(block(&cfg, || None));
    assert!(!block(&cfg, || Some(false)));
    cfg.strict_ocr = false;
    assert!(!block(&cfg, || panic!("no probe when strict guard off")));
}
