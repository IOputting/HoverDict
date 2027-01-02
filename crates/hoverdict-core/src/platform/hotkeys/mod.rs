//! Cross-platform global hotkeys, selection gestures, modifier-hold hover, and outside-click dismiss.

use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(target_os = "linux")]
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(target_os = "linux")]
use super::which;

mod state_machine;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::start_input_listener;
#[cfg(target_os = "macos")]
pub use macos::{request_listener_refresh, start_input_listener, using_key_events};
#[cfg(target_os = "windows")]
pub use windows::start_input_listener;

pub(crate) static LISTENER_CFG_VER: AtomicU64 = AtomicU64::new(1);
static HOTKEY_RECORDING: AtomicBool = AtomicBool::new(false);

/// `dwExtraInfo` tag stamped onto HoverDict's own synthetic copy probes (`Ctrl+Insert` / `Ctrl+C`)
/// so the Windows low-level keyboard hook ignores HoverDict's internal probes while still allowing
/// third-party shortcut/automation tools (Quicker, AutoHotkey, PowerToys, mouse macros) to
/// trigger HoverDict global hotkeys.
#[cfg(target_os = "windows")]
pub const HOVERDICT_SYNTHETIC_EXTRA_INFO: usize = 0x4844_4943;

/// Signal the input listener threads that ListenerConfig has been updated.
pub fn notify_listener_config_changed() {
    LISTENER_CFG_VER.fetch_add(1, Ordering::Release);
}

/// Temporarily pause global hotkeys, selection gestures, and hover lookup while the user
/// is recording a new shortcut in the Settings window.
pub fn set_hotkey_recording(recording: bool) {
    HOTKEY_RECORDING.store(recording, Ordering::SeqCst);
}

pub fn is_hotkey_recording() -> bool {
    HOTKEY_RECORDING.load(Ordering::Acquire)
}

#[cfg(any(not(target_os = "linux"), test))]
static SYNTHETIC_EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
#[cfg(any(not(target_os = "linux"), test))]
static SYNTHETIC_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

/// Temporarily suppress modifier-tap and hover-trigger detection while HoverDict
/// synthesizes a clipboard-copy keystroke (e.g. Ctrl+Insert on Windows, Cmd+C on macOS)
/// so the synthetic modifier never false-triggers `SelectionHotkeyTap` or `HoverTrigger`.
#[cfg(any(not(target_os = "linux"), test))]
pub fn suppress_synthetic_input(duration_ms: u64) {
    let base = SYNTHETIC_EPOCH.get_or_init(std::time::Instant::now);
    let until = base.elapsed().as_millis() as u64 + duration_ms;
    SYNTHETIC_UNTIL_MS.fetch_max(until, Ordering::SeqCst);
}

#[cfg(any(not(target_os = "linux"), test))]
pub fn is_synthetic_input_suppressed() -> bool {
    let until = SYNTHETIC_UNTIL_MS.load(Ordering::Acquire);
    if until == 0 {
        return false;
    }
    let Some(base) = SYNTHETIC_EPOCH.get() else {
        return false;
    };
    (base.elapsed().as_millis() as u64) < until
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputAction {
    Hotkey(String),
    SelectionHotkeyTap,
    SelectionGesture {
        is_multi_click: bool,
        started_on_text: bool,
        drag_span: Option<[i32; 4]>,
        evdev_delta: Option<(i32, i32)>,
    },
    /// Lightweight left-drag / double-click coordinates recorded even when built-in
    /// mouse selection probing is disabled (zero UIA/clipboard I/O), so external
    /// gesture tools (Quicker, WGestures, MouseInc, AHK) still anchor over the text.
    SelectionSpan([i32; 4]),
    /// Pointer coordinates at right/middle button press when built-in gestures are off,
    /// used as a last-resort anchor for keyboard-selected text triggered via external gestures.
    #[cfg(target_os = "windows")]
    ExternalGestureAnchor((i32, i32)),
    HoverTrigger,
    HoverRelease,
    CancelHover,
    OverlayPeek(bool),
    OutsideClick,
    Dismiss,
    ScrollWheel,
    MouseGesture {
        action: String,
        start_pos: Option<(i32, i32)>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct ListenerConfig {
    pub hotkeys: HashMap<String, String>,
    pub enable_mouse_selection: bool,
    pub enable_hover_lookup: bool,
    pub hover_modifier: String,
    pub selection_hold_ms: u64,
    pub hover_hold_ms: u64,
    pub hover_delay_ms: u64,
    pub enable_mouse_gestures: bool,
    pub gesture_button: String,
    pub gesture_min_distance_px: u32,
    pub gesture_actions: HashMap<String, String>,
}

pub fn parse_hotkey(spec: &str) -> (Vec<&'static str>, String) {
    let mut mods: Vec<&'static str> = Vec::new();
    let mut key = String::new();
    for part in spec.split('+').map(|s| s.trim().to_lowercase()) {
        match part.as_str() {
            "ctrl" | "control" => {
                if !mods.contains(&"ctrl") {
                    mods.push("ctrl");
                }
            }
            "alt" | "option" | "opt" => {
                if !mods.contains(&"alt") {
                    mods.push("alt");
                }
            }
            "shift" => {
                if !mods.contains(&"shift") {
                    mods.push("shift");
                }
            }
            "super" | "meta" | "win" | "cmd" | "command" => {
                if !mods.contains(&"super") {
                    mods.push("super");
                }
            }
            "" => {}
            other if key.is_empty() => key = other.to_string(),
            // Never turn a misspelled modifier into a bare global shortcut.
            _ => return (Vec::new(), String::new()),
        }
    }
    mods.sort_unstable();
    (mods, key)
}

/// Returns `Some("ctrl" | "alt" | "shift" | "super")` if `spec` is a single bare modifier key
/// (e.g. `"Ctrl"` or `"Alt"`), otherwise `None`.
pub fn pure_modifier_hotkey(spec: &str) -> Option<&'static str> {
    let (mods, key) = parse_hotkey(spec);
    if mods.len() == 1 && key.is_empty() {
        Some(mods[0])
    } else {
        None
    }
}

pub fn to_gnome_accel(spec: &str) -> String {
    let (mods, key) = parse_hotkey(spec);
    let mut out = String::new();
    if mods.contains(&"ctrl") {
        out.push_str("<Control>");
    }
    if mods.contains(&"alt") {
        out.push_str("<Alt>");
    }
    if mods.contains(&"shift") {
        out.push_str("<Shift>");
    }
    if mods.contains(&"super") {
        out.push_str("<Super>");
    }
    let gtk_key = match key.as_str() {
        "enter" | "return" => "Return",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "space" => "space",
        "backspace" => "BackSpace",
        "delete" => "Delete",
        "home" => "Home",
        "end" => "End",
        "pageup" => "Page_Up",
        "pagedown" => "Page_Down",
        "up" | "arrowup" => "Up",
        "down" | "arrowdown" => "Down",
        "left" | "arrowleft" => "Left",
        "right" | "arrowright" => "Right",
        "f1" => "F1",
        "f2" => "F2",
        "f3" => "F3",
        "f4" => "F4",
        "f5" => "F5",
        "f6" => "F6",
        "f7" => "F7",
        "f8" => "F8",
        "f9" => "F9",
        "f10" => "F10",
        "f11" => "F11",
        "f12" => "F12",
        other => other,
    };
    out.push_str(gtk_key);
    out
}


pub fn check_hotkey_conflicts(hotkeys: &HashMap<String, String>) -> Vec<String> {
    let mut conflicts = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();
    for (action, spec) in hotkeys {
        let s = spec.trim();
        if s.is_empty() {
            continue;
        }
        let norm = to_gnome_accel(s).to_lowercase();
        if let Some(prev) = seen.get(&norm) {
            conflicts.push(format!("快捷键 {s} 在「{prev}」与「{action}」之间重复"));
        } else {
            seen.insert(norm, action.clone());
        }
    }

    #[cfg(target_os = "linux")]
    if which("gsettings") {
        let schema = "org.gnome.settings-daemon.plugins.media-keys";
        if let Ok(out) = Command::new("gsettings")
            .args(["get", schema, "custom-keybindings"])
            .output()
        {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout);
                for path in parse_gsettings_str_list(&raw) {
                    if path.contains("/easydict-") || path.contains("/hoverdict-") {
                        continue;
                    }
                    let item_schema = format!("{schema}.custom-keybinding:{path}");
                    let binding = Command::new("gsettings")
                        .args(["get", &item_schema, "binding"])
                        .output()
                        .ok()
                        .map(|o| {
                            String::from_utf8_lossy(&o.stdout)
                                .trim()
                                .trim_matches('\'')
                                .to_string()
                        })
                        .unwrap_or_default();
                    if seen.contains_key(&binding.to_lowercase()) {
                        let name = Command::new("gsettings")
                            .args(["get", &item_schema, "name"])
                            .output()
                            .ok()
                            .map(|o| {
                                String::from_utf8_lossy(&o.stdout)
                                    .trim()
                                    .trim_matches('\'')
                                    .to_string()
                            })
                            .unwrap_or_default();
                        conflicts.push(format!("快捷键 {binding} 与系统快捷键「{name}」冲突"));
                    }
                }
            }
        }
    }
    conflicts
}

#[cfg(target_os = "linux")]
fn parse_gsettings_str_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_quote = false;
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch == '\'' {
            if in_quote {
                out.push(cur.clone());
                cur.clear();
                in_quote = false;
            } else {
                in_quote = true;
            }
        } else if in_quote {
            cur.push(ch);
        }
    }
    out
}

#[cfg(target_os = "linux")]
pub fn sync_gnome_hotkeys(hotkeys: &HashMap<String, String>, bin_path: &str) -> Result<usize, String> {
    if !which("gsettings") {
        return Err("gsettings unavailable".into());
    }
    let schema = "org.gnome.settings-daemon.plugins.media-keys";
    let base_path = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings";

    let out = Command::new("gsettings")
        .args(["get", schema, "custom-keybindings"])
        .output()
        .map_err(|e| e.to_string())?;
    let existing = parse_gsettings_str_list(&String::from_utf8_lossy(&out.stdout));
    let mut kept: Vec<String> = existing
        .into_iter()
        .filter(|p| !p.contains("/easydict-") && !p.contains("/hoverdict-"))
        .collect();

    let mut count = 0usize;
    for (action, spec) in hotkeys {
        if spec.trim().is_empty() || pure_modifier_hotkey(spec).is_some() {
            continue;
        }
        let path = format!("{base_path}/hoverdict-{action}/");
        let item_schema = format!("{schema}.custom-keybinding:{path}");
        let accel = to_gnome_accel(spec);
        let raw_cmd = if bin_path.contains(' ') {
            format!("\"{bin_path}\" --ctl {action}")
        } else {
            format!("{bin_path} --ctl {action}")
        };
        // Wrap values as single-quoted GVariant strings so gsettings never fails with
        // "expected end of input" when the command contains spaces or quotes.
        let gv_str = |s: &str| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"));
        let cmd_gv = gv_str(&raw_cmd);
        let name_gv = gv_str(&format!("HoverDict: {action}"));
        let accel_gv = gv_str(&accel);

        let _ = Command::new("gsettings").args(["set", &item_schema, "name", &name_gv]).status();
        let _ = Command::new("gsettings").args(["set", &item_schema, "command", &cmd_gv]).status();
        let _ = Command::new("gsettings").args(["set", &item_schema, "binding", &accel_gv]).status();
        kept.push(path);
        count += 1;
    }

    let gvariant = if kept.is_empty() {
        "@as []".to_string()
    } else {
        format!(
            "[{}]",
            kept.iter()
                .map(|p| format!("'{p}'"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let _ = Command::new("gsettings")
        .args(["set", schema, "custom-keybindings", &gvariant])
        .status();
    Ok(count)
}

#[cfg(not(target_os = "linux"))]
pub fn sync_gnome_hotkeys(_hotkeys: &HashMap<String, String>, _bin_path: &str) -> Result<usize, String> {
    Ok(0)
}

/// Returns true if the current process can read at least one keyboard `/dev/input/event*` device
/// (required on Linux for global evdev hotkeys and modifier-hold hover lookup).
#[cfg(target_os = "linux")]
pub fn has_evdev_access() -> bool {
    use std::os::unix::io::AsRawFd;
    if let Ok(entries) = std::fs::read_dir("/dev/input") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("event") {
                if let Ok(file) = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(entry.path())
                {
                    let (is_kbd, _) = linux::evdev_device_caps(file.as_raw_fd());
                    if is_kbd {
                        return true;
                    }
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_input_suppression_window_works() {
        suppress_synthetic_input(120);
        assert!(is_synthetic_input_suppressed());
        SYNTHETIC_UNTIL_MS.store(0, Ordering::SeqCst);
    }

    #[test]
    fn hotkey_parse_conflict_and_recording_state() {
        // Normalization, deduplication, and alias canonicalization
        assert_eq!(
            parse_hotkey("Shift + Control + Alt + ctrl + S"),
            (vec!["alt", "ctrl", "shift"], "s".to_string())
        );
        assert_eq!(
            parse_hotkey("Win+Meta+D"),
            (vec!["super"], "d".to_string())
        );
        assert_eq!(parse_hotkey("Option+Cmd+Z"), (vec!["alt", "super"], "z".into()));
        assert_eq!(parse_hotkey("Comand+Z"), (vec![], String::new()));
        assert_eq!(pure_modifier_hotkey("Ctrl"), Some("ctrl"));
        assert_eq!(pure_modifier_hotkey("Super"), Some("super"));
        assert_eq!(pure_modifier_hotkey("Ctrl+Alt"), None);
        assert_eq!(pure_modifier_hotkey("Ctrl+C"), None);

        // Conflict detection
        let mut ok_map = HashMap::new();
        ok_map.insert("toggle_mini".into(), "Ctrl+Alt+T".into());
        ok_map.insert("ocr_translate".into(), "Ctrl+Alt+O".into());
        assert!(check_hotkey_conflicts(&ok_map).is_empty());

        let mut dup_map = HashMap::new();
        dup_map.insert("toggle_mini".into(), "Alt+Ctrl+T".into());
        dup_map.insert("ocr_translate".into(), "Control+Alt+t".into());
        assert!(!check_hotkey_conflicts(&dup_map).is_empty());

        // Recording pause flag and config version bump
        let v0 = LISTENER_CFG_VER.load(Ordering::Acquire);
        notify_listener_config_changed();
        assert!(LISTENER_CFG_VER.load(Ordering::Acquire) > v0);

        set_hotkey_recording(true);
        assert!(is_hotkey_recording());
        set_hotkey_recording(false);
        assert!(!is_hotkey_recording());
    }
}
