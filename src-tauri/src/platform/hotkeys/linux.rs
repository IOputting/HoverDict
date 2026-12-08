use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::{
    is_hotkey_recording, parse_hotkey, pure_modifier_hotkey, InputAction, ListenerConfig,
    LISTENER_CFG_VER,
};
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const KEY_RELEASE: i32 = 0;
const KEY_PRESS: i32 = 1;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_TOUCH: u16 = 0x14A;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_WHEEL: u16 = 0x08;
const KEY_ESC: u16 = 1;

const KEY_LEFTCTRL: u16 = 29;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTALT: u16 = 100;
const KEY_LEFTMETA: u16 = 125;
const KEY_RIGHTMETA: u16 = 126;

#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    tv_sec: i64,
    tv_usec: i64,
    ev_type: u16,
    code: u16,
    value: i32,
}

fn key_to_evdev(key: &str) -> Option<u16> {
    Some(match key {
        "a" => 30, "b" => 48, "c" => 46, "d" => 32, "e" => 18, "f" => 33, "g" => 34, "h" => 35,
        "i" => 23, "j" => 36, "k" => 37, "l" => 38, "m" => 50, "n" => 49, "o" => 24, "p" => 25,
        "q" => 16, "r" => 19, "s" => 31, "t" => 20, "u" => 22, "v" => 47, "w" => 17, "x" => 45,
        "y" => 21, "z" => 44,
        "0" => 11, "1" => 2, "2" => 3, "3" => 4, "4" => 5, "5" => 6, "6" => 7, "7" => 8, "8" => 9, "9" => 10,
        "space" => 57, "enter" => 28, "tab" => 15, "esc" | "escape" => 1,
        "f1" => 59, "f2" => 60, "f3" => 61, "f4" => 62, "f5" => 63, "f6" => 64,
        "f7" => 65, "f8" => 66, "f9" => 67, "f10" => 68, "f11" => 87, "f12" => 88,
        _ => return None,
    })
}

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
                            drag_span: None,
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
            let mut sel_mod_down = false;
            let mut sel_mod_contaminated = false;
            let mut sel_mod_since: Option<Instant> = None;
            let mut last_fire: HashMap<String, Instant> = HashMap::new();
            let mut snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut local_ver = LISTENER_CFG_VER.load(Ordering::Acquire);

            let ev_size = std::mem::size_of::<InputEvent>();
            let mut raw_buf = vec![0u8; ev_size * 32];
            let mut pollfds: Vec<libc::pollfd> = files
                .iter()
                .map(|f| libc::pollfd {
                    fd: f.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();

            loop {
                for p in &mut pollfds {
                    p.revents = 0;
                }

                let ret = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 40) };
                if ret < 0 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }

                let now = Instant::now();
                let cur_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
                if cur_ver != local_ver {
                    snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    local_ver = cur_ver;
                }

                let recording = is_hotkey_recording();
                if recording {
                    hover_since = None;
                    hover_contaminated = true;
                    hover_triggered = false;
                    sel_mod_down = false;
                    sel_mod_contaminated = true;
                    sel_mod_since = None;
                }

                // Trigger hover OCR ONLY when:
                // 1) ONLY the single hover modifier key is held (pressed.len() == 1, no other key!)
                // 2) No other key or click has occurred since pressing it (!hover_contaminated)
                // 3) Modifier held alone >= 260ms (completely avoids Ctrl+C / Ctrl+V / Ctrl+S!)
                // 4) Mouse has been hovering stationary >= hover_delay_ms
                if !recording && snap.enable_hover_lookup && snap.hover_modifier == "none" {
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
                } else if !recording
                    && snap.enable_hover_lookup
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
                                if !recording {
                                    on_event(InputAction::Dismiss);
                                }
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
                                sel_mod_contaminated = true;
                                if !recording {
                                    on_event(InputAction::OutsideClick);
                                }
                            } else if ev.value == KEY_RELEASE && btn_down {
                                btn_down = false;
                                let elapsed = now.duration_since(down_at).as_secs_f32();
                                if !recording && snap.enable_mouse_selection {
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
                                                drag_span: None,
                                            });
                                        }
                                    } else if moved_px >= 6 && (0.02..=30.0).contains(&elapsed) {
                                        click_count = 0;
                                        on_event(InputAction::SelectionGesture {
                                            is_multi_click: false,
                                            started_on_text: false,
                                            drag_span: None,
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
                            if !recording {
                                on_event(InputAction::OutsideClick);
                            }
                            continue;
                        }
                        if ev.code == BTN_RIGHT && ev.value == KEY_PRESS {
                            if !recording {
                                on_event(InputAction::Dismiss);
                            }
                            continue;
                        }

                        if ev.value == KEY_PRESS {
                            pressed.insert(ev.code);
                            if recording {
                                continue;
                            }
                            if ev.code == KEY_ESC {
                                on_event(InputAction::Dismiss);
                            }
                            let mods = active_mods(&pressed);
                            let is_pure_hover_mod = mods.len() == 1 && mods[0] == snap.hover_modifier;
                            let sel_single_mod = snap
                                .hotkeys
                                .get("translate_selection")
                                .and_then(|s| pure_modifier_hotkey(s));
                            let is_pure_sel_mod = sel_single_mod
                                .map(|m| mods.len() == 1 && mods[0] == m && pressed.len() == 1 && !btn_down)
                                .unwrap_or(false);

                            let mut matched_hotkey = false;
                            for (action, spec) in &snap.hotkeys {
                                let (hmods, hkey) = parse_hotkey(spec);
                                if hkey.is_empty() {
                                    continue;
                                }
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
                                if is_pure_sel_mod && !sel_mod_down {
                                    sel_mod_down = true;
                                    sel_mod_contaminated = false;
                                    sel_mod_since = Some(now);
                                } else if !is_pure_sel_mod {
                                    sel_mod_contaminated = true;
                                }
                            } else {
                                if hover_since.is_some() {
                                    hover_contaminated = true;
                                }
                                if sel_mod_down {
                                    sel_mod_contaminated = true;
                                }
                                if !matched_hotkey {
                                    on_event(InputAction::Dismiss);
                                }
                            }
                        } else if ev.value == KEY_RELEASE {
                            pressed.remove(&ev.code);
                            if recording {
                                continue;
                            }
                            let mods = active_mods(&pressed);
                            let is_pure_hover_mod = mods.len() == 1 && mods[0] == snap.hover_modifier;
                            if is_modifier_code(ev.code) {
                                if sel_mod_down && pressed.is_empty() && !btn_down {
                                    let short_tap = sel_mod_since
                                        .map(|t| now.duration_since(t).as_millis() <= 650)
                                        .unwrap_or(false);
                                    if !sel_mod_contaminated && !hover_triggered && short_tap {
                                        let ok = last_fire
                                            .get("translate_selection")
                                            .map(|t| now.duration_since(*t).as_millis() > 350)
                                            .unwrap_or(true);
                                        if ok {
                                            last_fire.insert("translate_selection".into(), now);
                                            on_event(InputAction::SelectionHotkeyTap);
                                        }
                                    }
                                    sel_mod_down = false;
                                    sel_mod_contaminated = false;
                                    sel_mod_since = None;
                                }
                                if !is_pure_hover_mod {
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
            }
        })
        .ok();
}
