use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::{
    is_hotkey_recording, is_synthetic_input_suppressed, parse_hotkey, pure_modifier_hotkey,
    InputAction, ListenerConfig, LISTENER_CFG_VER,
};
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
            let mut prev_space = false;
            let mut down_pos = (0i32, 0i32);
            let mut last_click_pos = (0i32, 0i32);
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
            let mut sel_mod_down = false;
            let mut sel_mod_contaminated = false;
            let mut sel_mod_since: Option<Instant> = None;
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
                let space = is_down(0x20);

                if is_hotkey_recording() {
                    prev_lbtn = lbtn;
                    prev_rbtn = rbtn;
                    prev_esc = esc;
                    prev_space = space;
                    hover_since = None;
                    hover_contaminated = true;
                    hover_triggered = false;
                    sel_mod_down = false;
                    sel_mod_contaminated = true;
                    sel_mod_since = None;
                    active_hotkeys = snap.hotkeys.keys().cloned().collect();
                    continue;
                }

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
                    let click_gap =
                        (pt.x - last_click_pos.0).abs() + (pt.y - last_click_pos.1).abs();
                    let is_dbl =
                        now.duration_since(last_click_up).as_millis() < 450 && click_gap <= 10;
                    last_click_up = now;
                    last_click_pos = (pt.x, pt.y);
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
                    let ctrl_or_alt_held = is_down(VK_CONTROL as i32)
                        || is_down(VK_MENU as i32)
                        || is_down(VK_LWIN as i32)
                        || is_down(VK_RWIN as i32);
                    let on_text = down_on_text || crate::platform::selection::is_text_cursor();
                    if !window_moved && !ctrl_or_alt_held && (dist >= 10 || is_dbl) {
                        on_event(InputAction::SelectionGesture {
                            is_multi_click: is_dbl && dist < 10,
                            started_on_text: on_text,
                            drag_span: Some([down_pos.0, down_pos.1, pt.x, pt.y]),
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

                if space && !prev_space && mods.is_empty() {
                    on_event(InputAction::OverlayPeek(true));
                } else if !space && prev_space {
                    on_event(InputAction::OverlayPeek(false));
                }
                prev_space = space;

                // Global hotkeys (edge-triggered: holding down the combo never re-fires until released)
                for (action, spec) in &snap.hotkeys {
                    let (hmods, hkey) = parse_hotkey(spec);
                    if hkey.is_empty() {
                        continue;
                    }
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

                // Pure modifier hover (or modifier="none" for pure stationary hover).
                // Cover alphanumerics, F-keys, nav/editing keys (arrows, Backspace, Delete, Home/End,
                // PageUp/Down, Insert), numpad, and OEM punctuation so Ctrl+C / Ctrl+Left / Backspace
                // never false-trigger — even when the non-modifier key is tapped for <16ms between polls.
                let mut any_other_down = false;
                let mut any_other_tapped = false;
                let mut scan_vk = |vk: i32| {
                    let st = unsafe { GetAsyncKeyState(vk) } as u16;
                    if (st & 0x8000) != 0 {
                        any_other_down = true;
                    }
                    if (st & 0x0001) != 0 {
                        any_other_tapped = true;
                    }
                };
                for vk in 0x30..=0x5A {
                    scan_vk(vk);
                }
                for vk in 0x60..=0x7B {
                    scan_vk(vk);
                }
                for vk in 0x21..=0x2E {
                    scan_vk(vk);
                }
                for vk in 0xBA..=0xDF {
                    scan_vk(vk);
                }
                for vk in [0x08, 0x20, 0x0D, 0x09, VK_ESCAPE as i32] {
                    scan_vk(vk);
                }
                let any_other_key = any_other_down;
                let any_other_activity = any_other_down || any_other_tapped;

                if is_synthetic_input_suppressed() {
                    sel_mod_down = false;
                    sel_mod_contaminated = true;
                    sel_mod_since = None;
                    hover_since = None;
                    hover_contaminated = true;
                    hover_triggered = false;
                    continue;
                }

                // Single-modifier selection translation hotkey (e.g. "Ctrl" / "Alt" / "Shift")
                let sel_single_mod = snap
                    .hotkeys
                    .get("translate_selection")
                    .and_then(|s| pure_modifier_hotkey(s));
                if let Some(target_mod) = sel_single_mod {
                    let pure_sel_mod = !lbtn && !rbtn && mods.len() == 1 && mods[0] == target_mod;
                    if pure_sel_mod {
                        if !sel_mod_down {
                            sel_mod_down = true;
                            sel_mod_contaminated = any_other_key;
                            sel_mod_since = Some(now);
                        } else if any_other_activity {
                            sel_mod_contaminated = true;
                        }
                    } else if sel_mod_down {
                        if mods.is_empty() && !lbtn && !rbtn {
                            let short_tap = sel_mod_since
                                .map(|t| now.duration_since(t).as_millis() <= 650)
                                .unwrap_or(false);
                            if !sel_mod_contaminated
                                && !hover_triggered
                                && !any_other_activity
                                && short_tap
                            {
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
                        } else {
                            sel_mod_contaminated = true;
                        }
                    }
                } else {
                    sel_mod_down = false;
                    sel_mod_contaminated = false;
                    sel_mod_since = None;
                }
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
                        if hover_since.is_none() {
                            hover_since = Some(now);
                            hover_contaminated = any_other_key;
                            hover_triggered = false;
                        } else {
                            if any_other_activity {
                                hover_contaminated = true;
                            }
                            if !hover_contaminated && !hover_triggered {
                                if now.duration_since(hover_since.unwrap()).as_millis() as u64 >= 260
                                    && now.duration_since(last_mouse_move).as_millis() as u64
                                        >= snap.hover_delay_ms.max(150)
                                {
                                    hover_triggered = true;
                                    on_event(InputAction::HoverTrigger);
                                }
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
