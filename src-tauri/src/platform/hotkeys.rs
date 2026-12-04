//! Cross-platform global hotkeys, selection gestures, modifier-hold hover, and outside-click dismiss.

use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::fs::File;
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(target_os = "linux")]
use std::os::unix::io::AsRawFd;
#[cfg(target_os = "linux")]
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

static LISTENER_CFG_VER: AtomicU64 = AtomicU64::new(1);

/// Signal the input listener threads that `ListenerConfig` has been updated.
pub fn notify_listener_config_changed() {
    LISTENER_CFG_VER.fetch_add(1, Ordering::Release);
}

#[cfg(target_os = "linux")]
use super::which;

#[cfg(target_os = "linux")]
const EV_KEY: u16 = 0x01;
#[cfg(target_os = "linux")]
const EV_REL: u16 = 0x02;
#[cfg(target_os = "linux")]
const EV_ABS: u16 = 0x03;
#[cfg(target_os = "linux")]
const ABS_X: u16 = 0x00;
#[cfg(target_os = "linux")]
const ABS_Y: u16 = 0x01;
#[cfg(target_os = "linux")]
const ABS_MT_POSITION_X: u16 = 0x35;
#[cfg(target_os = "linux")]
const ABS_MT_POSITION_Y: u16 = 0x36;
#[cfg(target_os = "linux")]
const KEY_RELEASE: i32 = 0;
#[cfg(target_os = "linux")]
const KEY_PRESS: i32 = 1;

#[cfg(target_os = "linux")]
const BTN_LEFT: u16 = 0x110;
#[cfg(target_os = "linux")]
const BTN_RIGHT: u16 = 0x111;
#[cfg(target_os = "linux")]
const BTN_TOUCH: u16 = 0x14A;
#[cfg(target_os = "linux")]
const REL_X: u16 = 0x00;
#[cfg(target_os = "linux")]
const REL_Y: u16 = 0x01;
#[cfg(target_os = "linux")]
const REL_WHEEL: u16 = 0x08;
#[cfg(target_os = "linux")]
const KEY_ESC: u16 = 1;

#[cfg(target_os = "linux")]
const KEY_LEFTCTRL: u16 = 29;
#[cfg(target_os = "linux")]
const KEY_RIGHTCTRL: u16 = 97;
#[cfg(target_os = "linux")]
const KEY_LEFTSHIFT: u16 = 42;
#[cfg(target_os = "linux")]
const KEY_RIGHTSHIFT: u16 = 54;
#[cfg(target_os = "linux")]
const KEY_LEFTALT: u16 = 56;
#[cfg(target_os = "linux")]
const KEY_RIGHTALT: u16 = 100;
#[cfg(target_os = "linux")]
const KEY_LEFTMETA: u16 = 125;
#[cfg(target_os = "linux")]
const KEY_RIGHTMETA: u16 = 126;

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    tv_sec: i64,
    tv_usec: i64,
    ev_type: u16,
    code: u16,
    value: i32,
}

#[derive(Debug, Clone)]
pub enum InputAction {
    Hotkey(String),
    SelectionGesture {
        is_multi_click: bool,
        started_on_text: bool,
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

#[cfg(target_os = "linux")]
fn key_to_evdev(key: &str) -> Option<u16> {
    Some(match key {
        "a" => 30, "b" => 48, "c" => 46, "d" => 32, "e" => 18, "f" => 33, "g" => 34, "h" => 35,
        "i" => 23, "j" => 36, "k" => 37, "l" => 38, "m" => 50, "n" => 49, "o" => 24, "p" => 25,
        "q" => 16, "r" => 19, "s" => 31, "t" => 20, "u" => 22, "v" => 47, "w" => 17, "x" => 45,
        "y" => 21, "z" => 44,
        "0" => 11, "1" => 2, "2" => 3, "3" => 4, "4" => 5, "5" => 6, "6" => 7, "7" => 8, "8" => 9, "9" => 10,
        "space" => 57, "enter" => 28, "tab" => 15, "esc" | "escape" => 1,
        _ => return None,
    })
}

#[cfg(target_os = "linux")]
fn is_modifier_code(code: u16) -> bool {
    matches!(
        code,
        KEY_LEFTCTRL
            | KEY_RIGHTCTRL
            | KEY_LEFTSHIFT
            | KEY_RIGHTSHIFT
            | KEY_LEFTALT
            | KEY_RIGHTALT
            | KEY_LEFTMETA
            | KEY_RIGHTMETA
    )
}

#[cfg(target_os = "linux")]
fn active_mods(pressed: &HashSet<u16>) -> Vec<&'static str> {
    let mut mods = Vec::new();
    if pressed.contains(&KEY_LEFTALT) || pressed.contains(&KEY_RIGHTALT) {
        mods.push("alt");
    }
    if pressed.contains(&KEY_LEFTCTRL) || pressed.contains(&KEY_RIGHTCTRL) {
        mods.push("ctrl");
    }
    if pressed.contains(&KEY_LEFTSHIFT) || pressed.contains(&KEY_RIGHTSHIFT) {
        mods.push("shift");
    }
    if pressed.contains(&KEY_LEFTMETA) || pressed.contains(&KEY_RIGHTMETA) {
        mods.push("super");
    }
    mods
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
        if spec.trim().is_empty() {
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

#[cfg(target_os = "linux")]
pub fn start_input_listener<F>(cfg: Arc<Mutex<ListenerConfig>>, on_event: F)
where
    F: Fn(InputAction) + Send + 'static,
{
    std::thread::Builder::new()
        .name("hoverdict-evdev".into())
        .spawn(move || {
            let mut files: Vec<File> = Vec::new();
            if let Ok(entries) = std::fs::read_dir("/dev/input") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("event") {
                        if let Ok(f) = std::fs::OpenOptions::new()
                            .read(true)
                            .custom_flags(libc::O_NONBLOCK)
                            .open(entry.path())
                        {
                            files.push(f);
                        }
                    }
                }
            }
            if files.is_empty() {
                // Zero-privilege fallback when user is not in the `input` group:
                // poll PRIMARY selection changes so text selection popup still works out of the box!
                let mut last_sel =
                    crate::platform::selection::read_passive(None).unwrap_or_default();
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(220));
                    let enabled = cfg
                        .lock()
                        .map(|c| c.enable_mouse_selection)
                        .unwrap_or(true);
                    if !enabled {
                        continue;
                    }
                    let cur = crate::platform::selection::read_passive(None).unwrap_or_default();
                    if !cur.is_empty() && cur != last_sel {
                        last_sel = cur;
                        on_event(InputAction::SelectionGesture {
                            is_multi_click: false,
                            started_on_text: true,
                        });
                    }
                }
            }

            let mut pressed: HashSet<u16> = HashSet::new();
            let mut btn_down = false;
            let mut moved_px: i32 = 0;
            let mut last_abs_x: Option<i32> = None;
            let mut last_abs_y: Option<i32> = None;
            let mut down_at = Instant::now();
            let mut last_click_at = Instant::now() - std::time::Duration::from_secs(10);
            let mut last_mouse_move = Instant::now() - std::time::Duration::from_secs(10);
            let mut click_count: u8 = 0;
            let mut hover_since: Option<Instant> = None;
            let mut hover_contaminated = false;
            let mut hover_triggered = false;
            let mut hover_none_armed = true;
            let mut hover_none_moved: i32 = 0;
            let mut last_fire: HashMap<String, Instant> = HashMap::new();

            let ev_size = std::mem::size_of::<InputEvent>();
            let mut raw_buf = vec![0u8; ev_size * 32];

            loop {
                let mut pollfds: Vec<libc::pollfd> = files
                    .iter()
                    .map(|f| libc::pollfd {
                        fd: f.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    })
                    .collect();

                let ret = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 40) };
                if ret < 0 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }

                let now = Instant::now();
                let snap = cfg.lock().map(|c| c.clone()).unwrap_or(ListenerConfig {
                    hotkeys: HashMap::new(),
                    enable_mouse_selection: true,
                    enable_hover_lookup: true,
                    hover_modifier: "ctrl".into(),
                    hover_delay_ms: 350,
                });

                // Trigger hover OCR ONLY when:
                // 1) ONLY the single hover modifier key is held (pressed.len() == 1, no other key!)
                // 2) No other key or click has occurred since pressing it (!hover_contaminated)
                // 3) Modifier held alone >= 260ms (completely avoids Ctrl+C / Ctrl+V / Ctrl+S!)
                // 4) Mouse has been hovering stationary >= hover_delay_ms
                if snap.enable_hover_lookup && snap.hover_modifier == "none" {
                    if hover_none_armed
                        && !btn_down
                        && pressed.is_empty()
                        && now.duration_since(last_mouse_move).as_millis() as u64
                            >= snap.hover_delay_ms.max(250)
                    {
                        hover_none_armed = false;
                        hover_none_moved = 0;
                        on_event(InputAction::HoverTrigger);
                    }
                } else if snap.enable_hover_lookup
                    && hover_since.is_some()
                    && !hover_contaminated
                    && !hover_triggered
                    && !btn_down
                    && pressed.len() == 1
                    && now.duration_since(hover_since.unwrap()).as_millis() as u64 >= 260
                    && now.duration_since(last_mouse_move).as_millis() as u64
                        >= snap.hover_delay_ms.max(150)
                {
                    hover_triggered = true;
                    on_event(InputAction::HoverTrigger);
                }

                for (idx, pfd) in pollfds.iter().enumerate() {
                    if (pfd.revents & libc::POLLIN) == 0 {
                        continue;
                    }
                    let n = match files[idx].read(&mut raw_buf) {
                        Ok(n) if n >= ev_size => n,
                        _ => continue,
                    };
                    let mut off = 0;
                    while off + ev_size <= n {
                        let ev: InputEvent = unsafe {
                            std::ptr::read_unaligned(raw_buf.as_ptr().add(off) as *const InputEvent)
                        };
                        off += ev_size;

                        if ev.ev_type == EV_ABS {
                            if ev.code == ABS_X || ev.code == ABS_MT_POSITION_X {
                                if let Some(prev) = last_abs_x {
                                    let d = (ev.value - prev).abs();
                                    if d > 2 && d < 4000 {
                                        last_mouse_move = now;
                                        let scaled = (d / 4).max(1);
                                        hover_none_moved = hover_none_moved.saturating_add(scaled);
                                        if hover_none_moved >= 5 {
                                            hover_none_armed = true;
                                        }
                                        if btn_down {
                                            moved_px = moved_px.saturating_add(scaled);
                                        }
                                    }
                                }
                                last_abs_x = Some(ev.value);
                            } else if ev.code == ABS_Y || ev.code == ABS_MT_POSITION_Y {
                                if let Some(prev) = last_abs_y {
                                    let d = (ev.value - prev).abs();
                                    if d > 2 && d < 4000 {
                                        last_mouse_move = now;
                                        let scaled = (d / 4).max(1);
                                        hover_none_moved = hover_none_moved.saturating_add(scaled);
                                        if hover_none_moved >= 5 {
                                            hover_none_armed = true;
                                        }
                                        if btn_down {
                                            moved_px = moved_px.saturating_add(scaled);
                                        }
                                    }
                                }
                                last_abs_y = Some(ev.value);
                            }
                            continue;
                        }
                        if ev.ev_type == EV_REL {
                            if ev.code == REL_X || ev.code == REL_Y {
                                if ev.value.abs() > 1 {
                                    last_mouse_move = now;
                                    hover_none_moved = hover_none_moved.saturating_add(ev.value.abs());
                                    if hover_none_moved >= 5 {
                                        hover_none_armed = true;
                                    }
                                }
                                if btn_down {
                                    moved_px += ev.value.abs();
                                }
                            } else if ev.code == REL_WHEEL && ev.value != 0 {
                                hover_none_armed = false;
                                hover_none_moved = 0;
                                on_event(InputAction::Dismiss);
                            }
                            continue;
                        }
                        if ev.ev_type != EV_KEY {
                            continue;
                        }

                        if ev.code == BTN_LEFT {
                            if ev.value == KEY_PRESS {
                                btn_down = true;
                                moved_px = 0;
                                last_abs_x = None;
                                last_abs_y = None;
                                down_at = now;
                                hover_contaminated = true;
                                on_event(InputAction::OutsideClick);
                            } else if ev.value == KEY_RELEASE && btn_down {
                                btn_down = false;
                                let elapsed = now.duration_since(down_at).as_secs_f32();
                                if snap.enable_mouse_selection {
                                    let is_quick_click = moved_px < 14 && elapsed < 0.45;
                                    let within_dbl =
                                        now.duration_since(last_click_at).as_secs_f32() <= 0.48;
                                    if is_quick_click && within_dbl {
                                        click_count = click_count.saturating_add(1);
                                        last_click_at = now;
                                        if click_count >= 2 {
                                            on_event(InputAction::SelectionGesture {
                                                is_multi_click: true,
                                                started_on_text: false,
                                            });
                                        }
                                    } else if moved_px >= 6 && (0.02..=30.0).contains(&elapsed) {
                                        click_count = 0;
                                        on_event(InputAction::SelectionGesture {
                                            is_multi_click: false,
                                            started_on_text: false,
                                        });
                                    } else if is_quick_click {
                                        click_count = 1;
                                        last_click_at = now;
                                    }
                                }
                            }
                            continue;
                        }

                        if ev.code == BTN_TOUCH && ev.value == KEY_PRESS {
                            on_event(InputAction::OutsideClick);
                            continue;
                        }
                        if ev.code == BTN_RIGHT && ev.value == KEY_PRESS {
                            on_event(InputAction::Dismiss);
                            continue;
                        }

                        if ev.value == KEY_PRESS {
                            if ev.code == KEY_ESC {
                                on_event(InputAction::Dismiss);
                            }
                            pressed.insert(ev.code);
                            let mods = active_mods(&pressed);
                            let is_pure_hover_mod = mods.len() == 1 && mods[0] == snap.hover_modifier;

                            let mut matched_hotkey = false;
                            for (action, spec) in &snap.hotkeys {
                                let (hmods, hkey) = parse_hotkey(spec);
                                if key_to_evdev(&hkey) == Some(ev.code) && hmods == mods {
                                    matched_hotkey = true;
                                    let ok = last_fire
                                        .get(action)
                                        .map(|t| now.duration_since(*t).as_millis() > 350)
                                        .unwrap_or(true);
                                    if ok {
                                        last_fire.insert(action.clone(), now);
                                        on_event(InputAction::Hotkey(action.clone()));
                                    }
                                }
                            }

                            if is_modifier_code(ev.code) {
                                if is_pure_hover_mod && hover_since.is_none() {
                                    hover_since = Some(now);
                                    hover_contaminated = false;
                                    hover_triggered = false;
                                } else if !is_pure_hover_mod {
                                    hover_contaminated = true;
                                }
                            } else {
                                if hover_since.is_some() {
                                    hover_contaminated = true;
                                }
                                if !matched_hotkey {
                                    on_event(InputAction::Dismiss);
                                }
                            }
                        } else if ev.value == KEY_RELEASE {
                            pressed.remove(&ev.code);
                            let mods = active_mods(&pressed);
                            let is_pure_hover_mod = mods.len() == 1 && mods[0] == snap.hover_modifier;
                            if is_modifier_code(ev.code) && !is_pure_hover_mod {
                                if hover_triggered {
                                    on_event(InputAction::HoverRelease);
                                }
                                hover_since = None;
                                hover_contaminated = false;
                                hover_triggered = false;
                            }
                        }
                    }
                }
            }
        })
        .ok();
}

#[cfg(target_os = "windows")]
fn key_to_vk(key: &str) -> Option<i32> {
    if key.len() == 1 {
        let b = key.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some((b - b'a' + 0x41) as i32);
        }
        if b.is_ascii_digit() {
            return Some(b as i32);
        }
    }
    Some(match key {
        "space" => 0x20,
        "enter" => 0x0D,
        "tab" => 0x09,
        "esc" | "escape" => 0x1B,
        "f1" => 0x70,
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7A,
        "f12" => 0x7B,
        _ => return None,
    })
}

#[cfg(target_os = "windows")]
pub fn start_input_listener<F>(cfg: Arc<Mutex<ListenerConfig>>, on_event: F)
where
    F: Fn(InputAction) + Send + 'static,
{
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_LWIN, VK_MENU, VK_RBUTTON,
        VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetWindowRect,
    };

    let is_down = |vk: i32| -> bool { (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0 };

    std::thread::Builder::new()
        .name("hoverdict-win-input".into())
        .spawn(move || {
            let mut prev_lbtn = false;
            let mut prev_rbtn = false;
            let mut prev_esc = false;
            let mut down_pos = (0i32, 0i32);
            let mut down_on_text = false;
            let mut down_fg_hwnd: isize = 0;
            let mut down_fg_rect = (0i32, 0i32, 0i32, 0i32);
            let mut last_click_up = Instant::now() - std::time::Duration::from_secs(10);
            let mut last_mouse_move = Instant::now() - std::time::Duration::from_secs(10);
            let mut prev_pos = (0i32, 0i32);
            let mut last_fire: HashMap<String, Instant> = HashMap::new();
            let mut active_hotkeys: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut hover_since: Option<Instant> = None;
            let mut hover_contaminated = false;
            let mut hover_triggered = false;
            let mut hover_none_armed = true;
            let mut hover_none_anchor = (0i32, 0i32);
            let mut snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut local_ver = LISTENER_CFG_VER.load(Ordering::Acquire);

            loop {
                std::thread::sleep(std::time::Duration::from_millis(16));
                let now = Instant::now();
                let cur_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
                if cur_ver != local_ver {
                    snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    local_ver = cur_ver;
                }

                let mut pt = POINT { x: 0, y: 0 };
                unsafe { GetCursorPos(&mut pt) };
                if (pt.x - prev_pos.0).abs() + (pt.y - prev_pos.1).abs() > 2 {
                    last_mouse_move = now;
                    prev_pos = (pt.x, pt.y);
                    if (pt.x - hover_none_anchor.0).abs() + (pt.y - hover_none_anchor.1).abs() >= 5 {
                        hover_none_armed = true;
                    }
                }
                let lbtn = is_down(VK_LBUTTON as i32);
                let rbtn = is_down(VK_RBUTTON as i32);
                let esc = is_down(VK_ESCAPE as i32);

                if lbtn && !prev_lbtn {
                    down_pos = (pt.x, pt.y);
                    down_on_text = crate::platform::selection::is_text_cursor();
                    let fg = unsafe { GetForegroundWindow() };
                    down_fg_hwnd = fg as isize;
                    let mut rc = RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    if !fg.is_null() && unsafe { GetWindowRect(fg, &mut rc) } != 0 {
                        down_fg_rect = (rc.left, rc.top, rc.right, rc.bottom);
                    } else {
                        down_fg_rect = (0, 0, 0, 0);
                    }
                    on_event(InputAction::OutsideClick);
                } else if lbtn && prev_lbtn {
                    // Track I-beam cursor during drag too (covers drags starting on a margin or link)
                    if !down_on_text && crate::platform::selection::is_text_cursor() {
                        down_on_text = true;
                    }
                } else if !lbtn && prev_lbtn && snap.enable_mouse_selection {
                    let dist = (pt.x - down_pos.0).abs() + (pt.y - down_pos.1).abs();
                    let is_dbl = now.duration_since(last_click_up).as_millis() < 420;
                    last_click_up = now;
                    // Suppress drags that moved or resized the foreground window (titlebar / border drag)
                    let mut window_moved = false;
                    let fg = unsafe { GetForegroundWindow() };
                    if down_fg_hwnd != 0 && (fg as isize) == down_fg_hwnd {
                        let mut rc = RECT {
                            left: 0,
                            top: 0,
                            right: 0,
                            bottom: 0,
                        };
                        if unsafe { GetWindowRect(fg, &mut rc) } != 0 {
                            let cur_rect = (rc.left, rc.top, rc.right, rc.bottom);
                            if cur_rect != down_fg_rect {
                                window_moved = true;
                            }
                        }
                    }
                    let on_text = down_on_text || crate::platform::selection::is_text_cursor();
                    if !window_moved && (dist >= 6 || is_dbl) {
                        on_event(InputAction::SelectionGesture {
                            is_multi_click: is_dbl && dist < 6,
                            started_on_text: on_text,
                        });
                    }
                }
                if rbtn && !prev_rbtn {
                    on_event(InputAction::OutsideClick);
                }
                if esc && !prev_esc {
                    on_event(InputAction::Dismiss);
                }
                prev_lbtn = lbtn;
                prev_rbtn = rbtn;
                prev_esc = esc;

                let mut mods: Vec<&'static str> = Vec::new();
                if is_down(VK_MENU as i32) {
                    mods.push("alt");
                }
                if is_down(VK_CONTROL as i32) {
                    mods.push("ctrl");
                }
                if is_down(VK_SHIFT as i32) {
                    mods.push("shift");
                }
                if is_down(VK_LWIN as i32) || is_down(VK_RWIN as i32) {
                    mods.push("super");
                }
                mods.sort_unstable();

                // Global hotkeys (edge-triggered: holding down the combo never re-fires until released)
                for (action, spec) in &snap.hotkeys {
                    let (hmods, hkey) = parse_hotkey(spec);
                    let pressed_now = key_to_vk(&hkey)
                        .map(|vk| hmods == mods && is_down(vk))
                        .unwrap_or(false);
                    if pressed_now {
                        if !active_hotkeys.contains(action) {
                            active_hotkeys.insert(action.clone());
                            let ok = last_fire
                                .get(action)
                                .map(|t| now.duration_since(*t).as_millis() > 350)
                                .unwrap_or(true);
                            if ok {
                                last_fire.insert(action.clone(), now);
                                on_event(InputAction::Hotkey(action.clone()));
                            }
                        }
                    } else {
                        active_hotkeys.remove(action);
                    }
                }

                // Pure modifier hover (or modifier="none" for pure stationary hover)
                let any_other_key = (0x30..=0x5A).any(is_down)
                    || is_down(0x20)
                    || is_down(0x0D)
                    || is_down(0x09)
                    || esc;
                if snap.enable_hover_lookup && snap.hover_modifier == "none" {
                    if lbtn || rbtn || !mods.is_empty() || any_other_key {
                        hover_none_armed = false;
                        hover_none_anchor = (pt.x, pt.y);
                    } else if hover_none_armed
                        && now.duration_since(last_mouse_move).as_millis() as u64
                            >= snap.hover_delay_ms.max(250)
                    {
                        hover_none_armed = false;
                        hover_none_anchor = (pt.x, pt.y);
                        on_event(InputAction::HoverTrigger);
                    }
                    hover_since = None;
                    hover_contaminated = false;
                    hover_triggered = false;
                } else {
                    let pure_hover = snap.enable_hover_lookup
                        && !lbtn
                        && !rbtn
                        && mods.len() == 1
                        && mods[0] == snap.hover_modifier;
                    if pure_hover {
                        if any_other_key {
                            hover_contaminated = true;
                        }
                        if hover_since.is_none() {
                            hover_since = Some(now);
                            hover_contaminated = any_other_key;
                            hover_triggered = false;
                        } else if !hover_contaminated && !hover_triggered {
                            if now.duration_since(hover_since.unwrap()).as_millis() as u64 >= 260
                                && now.duration_since(last_mouse_move).as_millis() as u64
                                    >= snap.hover_delay_ms.max(150)
                            {
                                hover_triggered = true;
                                on_event(InputAction::HoverTrigger);
                            }
                        }
                    } else {
                        if hover_triggered {
                            on_event(InputAction::HoverRelease);
                        }
                        hover_since = None;
                        hover_contaminated = false;
                        hover_triggered = false;
                    }
                }
            }
        })
        .ok();
}

#[cfg(target_os = "macos")]
fn key_to_macos_code(key: &str) -> Option<u16> {
    Some(match key {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7,
        "c" => 8, "v" => 9, "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15,
        "y" => 16, "t" => 17, "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22,
        "5" => 23, "9" => 25, "7" => 26, "8" => 28, "0" => 29, "o" => 31, "u" => 32,
        "i" => 34, "p" => 35, "enter" => 36, "l" => 37, "j" => 38, "k" => 40, "n" => 45,
        "m" => 46, "tab" => 48, "space" => 49, "esc" | "escape" => 53,
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
pub fn start_input_listener<F>(cfg: Arc<Mutex<ListenerConfig>>, on_event: F)
where
    F: Fn(InputAction) + Send + 'static,
{
    use std::ffi::c_char;

    type KeyStateFn = unsafe extern "C" fn(i32, u16) -> bool;
    type ButtonStateFn = unsafe extern "C" fn(i32, u32) -> bool;
    type FlagsStateFn = unsafe extern "C" fn(i32) -> u64;

    std::thread::Builder::new()
        .name("hoverdict-mac-input".into())
        .spawn(move || unsafe {
            let cg = libc::dlopen(
                b"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics\0".as_ptr()
                    as *const c_char,
                libc::RTLD_LAZY,
            );
            if cg.is_null() {
                return;
            }
            let load = |name: &[u8]| libc::dlsym(cg, name.as_ptr() as *const c_char);
            let p_key = load(b"CGEventSourceKeyState\0");
            let p_btn = load(b"CGEventSourceButtonState\0");
            let p_flg = load(b"CGEventSourceFlagsState\0");
            if p_key.is_null() || p_btn.is_null() || p_flg.is_null() {
                return;
            }
            let key_state: KeyStateFn = std::mem::transmute_copy(&p_key);
            let btn_state: ButtonStateFn = std::mem::transmute_copy(&p_btn);
            let flags_state: FlagsStateFn = std::mem::transmute_copy(&p_flg);

            const COMBINED: i32 = 0; // kCGEventSourceStateCombinedSessionState
            let mut prev_lbtn = false;
            let mut prev_rbtn = false;
            let mut prev_esc = false;
            let mut down_pos = (0i32, 0i32);
            let mut last_click_up = Instant::now() - std::time::Duration::from_secs(10);
            let mut last_mouse_move = Instant::now() - std::time::Duration::from_secs(10);
            let mut prev_pos = (0i32, 0i32);
            let mut last_fire: HashMap<String, Instant> = HashMap::new();
            let mut active_hotkeys: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut hover_since: Option<Instant> = None;
            let mut hover_contaminated = false;
            let mut hover_triggered = false;
            let mut hover_none_armed = true;
            let mut hover_none_anchor = (0i32, 0i32);
            let mut snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut local_ver = LISTENER_CFG_VER.load(Ordering::Acquire);

            loop {
                std::thread::sleep(std::time::Duration::from_millis(16));
                let now = Instant::now();
                let cur_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
                if cur_ver != local_ver {
                    snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    local_ver = cur_ver;
                }

                let lbtn = btn_state(COMBINED, 0);
                let rbtn = btn_state(COMBINED, 1);
                let esc = key_state(COMBINED, 53);
                let cur = crate::platform::cursor::query_pointer_fast().unwrap_or((0, 0));
                if (cur.0 - prev_pos.0).abs() + (cur.1 - prev_pos.1).abs() > 2 {
                    last_mouse_move = now;
                    prev_pos = cur;
                    if (cur.0 - hover_none_anchor.0).abs() + (cur.1 - hover_none_anchor.1).abs() >= 5 {
                        hover_none_armed = true;
                    }
                }

                if lbtn && !prev_lbtn {
                    down_pos = cur;
                    on_event(InputAction::OutsideClick);
                } else if !lbtn && prev_lbtn && snap.enable_mouse_selection {
                    let dist = (cur.0 - down_pos.0).abs() + (cur.1 - down_pos.1).abs();
                    let is_dbl = now.duration_since(last_click_up).as_millis() < 420;
                    last_click_up = now;
                    if dist >= 6 || is_dbl {
                        on_event(InputAction::SelectionGesture {
                            is_multi_click: is_dbl && dist < 6,
                            started_on_text: false,
                        });
                    }
                }
                if rbtn && !prev_rbtn {
                    on_event(InputAction::OutsideClick);
                }
                if esc && !prev_esc {
                    on_event(InputAction::Dismiss);
                }
                prev_lbtn = lbtn;
                prev_rbtn = rbtn;
                prev_esc = esc;

                let flags = flags_state(COMBINED);
                let mut mods: Vec<&'static str> = Vec::new();
                if (flags & (1 << 17)) != 0 {
                    mods.push("shift");
                }
                if (flags & (1 << 18)) != 0 {
                    mods.push("ctrl");
                }
                if (flags & (1 << 19)) != 0 {
                    mods.push("alt");
                }
                if (flags & (1 << 20)) != 0 {
                    mods.push("super");
                }
                mods.sort_unstable();

                // Global hotkeys (edge-triggered: holding down the combo never re-fires until released)
                for (action, spec) in &snap.hotkeys {
                    let (hmods, hkey) = parse_hotkey(spec);
                    let pressed_now = key_to_macos_code(&hkey)
                        .map(|kc| hmods == mods && key_state(COMBINED, kc))
                        .unwrap_or(false);
                    if pressed_now {
                        if !active_hotkeys.contains(action) {
                            active_hotkeys.insert(action.clone());
                            let ok = last_fire
                                .get(action)
                                .map(|t| now.duration_since(*t).as_millis() > 350)
                                .unwrap_or(true);
                            if ok {
                                last_fire.insert(action.clone(), now);
                                on_event(InputAction::Hotkey(action.clone()));
                            }
                        }
                    } else {
                        active_hotkeys.remove(action);
                    }
                }

                let any_other_key = (0u16..=53).any(|kc| key_state(COMBINED, kc));
                if snap.enable_hover_lookup && snap.hover_modifier == "none" {
                    if lbtn || rbtn || !mods.is_empty() || any_other_key {
                        hover_none_armed = false;
                        hover_none_anchor = cur;
                    } else if hover_none_armed
                        && now.duration_since(last_mouse_move).as_millis() as u64
                            >= snap.hover_delay_ms.max(250)
                    {
                        hover_none_armed = false;
                        hover_none_anchor = cur;
                        on_event(InputAction::HoverTrigger);
                    }
                    hover_since = None;
                    hover_contaminated = false;
                    hover_triggered = false;
                } else {
                    let pure_hover = snap.enable_hover_lookup
                        && !lbtn
                        && !rbtn
                        && mods.len() == 1
                        && mods[0] == snap.hover_modifier;
                    if pure_hover {
                        if any_other_key {
                            hover_contaminated = true;
                        }
                        if hover_since.is_none() {
                            hover_since = Some(now);
                            hover_contaminated = any_other_key;
                            hover_triggered = false;
                        } else if !hover_contaminated && !hover_triggered {
                            if now.duration_since(hover_since.unwrap()).as_millis() as u64 >= 260
                                && now.duration_since(last_mouse_move).as_millis() as u64
                                    >= snap.hover_delay_ms.max(150)
                            {
                                hover_triggered = true;
                                on_event(InputAction::HoverTrigger);
                            }
                        }
                    } else {
                        if hover_triggered {
                            on_event(InputAction::HoverRelease);
                        }
                        hover_since = None;
                        hover_contaminated = false;
                        hover_triggered = false;
                    }
                }
            }
        })
        .ok();
}
