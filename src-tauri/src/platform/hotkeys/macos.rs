use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::{
    is_hotkey_recording, parse_hotkey, pure_modifier_hotkey, InputAction, ListenerConfig,
    LISTENER_CFG_VER,
};
fn key_to_macos_code(key: &str) -> Option<u16> {
    Some(match key {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7,
        "c" => 8, "v" => 9, "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15,
        "y" => 16, "t" => 17, "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22,
        "5" => 23, "9" => 25, "7" => 26, "8" => 28, "0" => 29, "o" => 31, "u" => 32,
        "i" => 34, "p" => 35, "enter" => 36, "l" => 37, "j" => 38, "k" => 40, "n" => 45,
        "m" => 46, "tab" => 48, "space" => 49, "esc" | "escape" => 53,
        "f1" => 122, "f2" => 120, "f3" => 99, "f4" => 118, "f5" => 96, "f6" => 97,
        "f7" => 98, "f8" => 100, "f9" => 101, "f10" => 109, "f11" => 103, "f12" => 111,
        _ => return None,
    })
}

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
                c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics".as_ptr(),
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
            let mut prev_space = false;
            let mut down_pos = (0i32, 0i32);
            let mut last_click_pos = (0i32, 0i32);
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

                let lbtn = btn_state(COMBINED, 0);
                let rbtn = btn_state(COMBINED, 1);
                let esc = key_state(COMBINED, 53);
                let space = key_state(COMBINED, 49);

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
                    let click_gap =
                        (cur.0 - last_click_pos.0).abs() + (cur.1 - last_click_pos.1).abs();
                    let is_dbl =
                        now.duration_since(last_click_up).as_millis() < 450 && click_gap <= 10;
                    last_click_up = now;
                    last_click_pos = cur;
                    if dist >= 10 || is_dbl {
                        on_event(InputAction::SelectionGesture {
                            is_multi_click: is_dbl && dist < 10,
                            started_on_text: false,
                            drag_span: Some([down_pos.0, down_pos.1, cur.0, cur.1]),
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

                let any_other_key = (0u16..=53).any(|kc| key_state(COMBINED, kc))
                    || [96u16, 97, 98, 99, 100, 101, 103, 109, 111, 118, 120, 122]
                        .iter()
                        .any(|&kc| key_state(COMBINED, kc));

                if super::is_synthetic_input_suppressed() {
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
                        } else if any_other_key {
                            sel_mod_contaminated = true;
                        }
                    } else if sel_mod_down {
                        if mods.is_empty() && !lbtn && !rbtn && !any_other_key {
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
                        match hover_since {
                            None => {
                                hover_since = Some(now);
                                hover_contaminated = any_other_key;
                                hover_triggered = false;
                            }
                            Some(since)
                                if !hover_contaminated
                                    && !hover_triggered
                                    && now.duration_since(since).as_millis() as u64 >= 260
                                    && now.duration_since(last_mouse_move).as_millis() as u64
                                        >= snap.hover_delay_ms.max(150) =>
                            {
                                hover_triggered = true;
                                on_event(InputAction::HoverTrigger);
                            }
                            Some(_) => {}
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
