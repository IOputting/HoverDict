//! Cross-platform global hotkeys, selection gestures, modifier-hold hover, and outside-click dismiss.

use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(target_os = "linux")]
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(target_os = "linux")]
use super::which;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::start_input_listener;
#[cfg(target_os = "macos")]
pub use macos::start_input_listener;
#[cfg(target_os = "windows")]
pub use windows::start_input_listener;

pub(crate) static LISTENER_CFG_VER: AtomicU64 = AtomicU64::new(1);
static HOTKEY_RECORDING: AtomicBool = AtomicBool::new(false);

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

#[derive(Debug, Clone)]
pub enum InputAction {
    Hotkey(String),
    SelectionHotkeyTap,
    SelectionGesture {
        is_multi_click: bool,
        started_on_text: bool,
        drag_span: Option<[i32; 4]>,
    },
    HoverTrigger,
    HoverRelease,
    OutsideClick,
    Dismiss,
}

#[derive(Debug, Clone)]
pub struct ListenerConfig {
    pub hotkeys: HashMap<String, String>,
    pub enable_mouse_selection: bool,
    pub enable_hover_lookup: bool,
    pub hover_modifier: String,
    pub hover_delay_ms: u64,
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
            "alt" => {
                if !mods.contains(&"alt") {
                    mods.push("alt");
                }
            }
            "shift" => {
                if !mods.contains(&"shift") {
                    mods.push("shift");
                }
            }
            "super" | "meta" | "win" => {
                if !mods.contains(&"super") {
                    mods.push("super");
                }
            }
            "" => {}
            other => key = other.to_string(),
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
    out.push_str(&key);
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

    let gvariant = format!(
        "[{}]",
        kept.iter()
            .map(|p| format!("'{p}'"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let _ = Command::new("gsettings")
        .args(["set", schema, "custom-keybindings", &gvariant])
        .status();
    Ok(count)
}

#[cfg(not(target_os = "linux"))]
pub fn sync_gnome_hotkeys(_hotkeys: &HashMap<String, String>, _bin_path: &str) -> Result<usize, String> {
    Ok(0)
}

/// Returns true if the current process can read at least one `/dev/input/event*` device
/// (required on Linux for global evdev modifier-hold hover lookup). Always true on Win/macOS.
#[allow(dead_code)]
pub fn has_evdev_access() -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = std::fs::read_dir("/dev/input") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("event")
                    && std::fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(entry.path())
                        .is_ok()
                {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}
