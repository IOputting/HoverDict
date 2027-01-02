use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::state_machine::InputStateMachine;
use super::{
    is_hotkey_recording, is_synthetic_input_suppressed, InputAction, ListenerConfig,
    LISTENER_CFG_VER,
};

static USING_EVENTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static REFRESH_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn using_key_events() -> bool {
    USING_EVENTS.load(Ordering::Acquire)
}

pub fn request_listener_refresh() {
    REFRESH_REQUESTED.store(true, Ordering::Release);
}

fn key_to_macos_code(key: &str) -> Option<u16> {
    Some(match key {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7,
        "c" => 8, "v" => 9, "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15,
        "y" => 16, "t" => 17, "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22,
        "5" => 23, "9" => 25, "7" => 26, "8" => 28, "0" => 29, "o" => 31, "u" => 32,
        "i" => 34, "p" => 35, "enter" => 36, "l" => 37, "j" => 38, "k" => 40, "n" => 45,
        "m" => 46, "tab" => 48, "space" => 49, "esc" | "escape" => 53,
        "left" | "arrowleft" => 123, "right" | "arrowright" => 124,
        "down" | "arrowdown" => 125, "up" | "arrowup" => 126,
        "home" => 115, "end" => 119, "pageup" => 116, "pagedown" => 121,
        "backspace" => 51, "delete" => 117,
        "f1" => 122, "f2" => 120, "f3" => 99, "f4" => 118, "f5" => 96, "f6" => 97,
        "f7" => 98, "f8" => 100, "f9" => 101, "f10" => 109, "f11" => 103, "f12" => 111,
        _ => return None,
    })
}

pub fn start_input_listener<F>(cfg: Arc<Mutex<ListenerConfig>>, on_event: F)
where
    F: Fn(InputAction) + Send + 'static,
{
    extern "C" {
        fn hd_start_key_events() -> bool;
        fn hd_scroll_count() -> u32;
        fn hd_wait_key_event(flags: *mut u64) -> i32;
        fn CGEventSourceKeyState(state: i32, code: u16) -> bool;
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
        fn CGEventSourceFlagsState(state: i32) -> u64;
    }

    if let Err(err) = std::thread::Builder::new()
        .name("hoverdict-mac-input".into())
        .spawn(move || unsafe {
            let mut events = hd_start_key_events();
            USING_EVENTS.store(events, Ordering::Release);
            crate::core::log::info("input", if events {
                "Using read-only macOS key events"
            } else {
                "Using keyboard snapshots (event monitoring unavailable)"
            });
            const COMBINED: i32 = 0; // kCGEventSourceStateCombinedSessionState
            let snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut local_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
            let mut sm = InputStateMachine::new(snap, Instant::now());
            let mut scroll_count = hd_scroll_count();
            let mut ctrl_was_down = false;
            let mut prev_lbtn = false;
            let mut prev_rbtn = false;
            let mut prev_mbtn = false;
            let mut prev_cur = crate::platform::cursor::query_pointer_fast().unwrap_or((0, 0));

            let emit_all = |acts: Vec<InputAction>| {
                for act in acts {
                    on_event(act);
                }
            };

            loop {
                if REFRESH_REQUESTED.swap(false, Ordering::AcqRel) {
                    let next_events = hd_start_key_events();
                    if next_events != events {
                        events = next_events;
                        USING_EVENTS.store(events, Ordering::Release);
                        crate::core::log::info(
                            "input",
                            if events {
                                "Upgraded macOS listener to read-only key events"
                            } else {
                                "macOS listener using keyboard snapshots"
                            },
                        );
                    }
                }
                let mut flags = 0;
                let change = if events {
                    hd_wait_key_event(&mut flags)
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    i32::MIN
                };
                if change == i32::MIN {
                    flags = CGEventSourceFlagsState(COMBINED);
                }
                let down = |kc: u16| {
                    let code = i32::from(kc) + 1;
                    change == code || (change != -code && CGEventSourceKeyState(COMBINED, kc))
                };
                let now = Instant::now();
                let cur_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
                if cur_ver != local_ver {
                    let next = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    sm.update_config(next);
                    local_ver = cur_ver;
                }

                let lbtn = CGEventSourceButtonState(COMBINED, 0);
                let rbtn = CGEventSourceButtonState(COMBINED, 1);
                let mbtn = CGEventSourceButtonState(COMBINED, 2);
                let esc = down(53);
                let space = down(49);
                let recording = is_hotkey_recording();
                let ctrl_or_alt_held = (flags & ((1 << 18) | (1 << 19) | (1 << 20))) != 0;

                let cur = crate::platform::cursor::query_pointer_fast().unwrap_or(prev_cur);
                prev_cur = cur;
                if !recording {
                    if sm.is_gesture_active() {
                        sm.on_gesture_move(cur);
                    }
                    sm.on_mouse_move(cur, now, || false);
                }

                if lbtn && !prev_lbtn {
                    if !recording {
                        let _ = crate::platform::selection::external_foreground_id();
                    }
                    emit_all(sm.on_lbutton_down(cur, false, recording));
                } else if !lbtn && prev_lbtn {
                    // Allow drag-selecting inside a previously inactive window (macOS activates
                    // the target app on mouse-down); only reject if no external target owns focus.
                    let up_pid = crate::platform::apple::pid();
                    let invalid_target = up_pid == 0 || up_pid == std::process::id();
                    emit_all(sm.on_lbutton_up(
                        cur,
                        now,
                        invalid_target,
                        false,
                        ctrl_or_alt_held,
                        recording,
                    ));
                }
                if rbtn && !prev_rbtn {
                    if !recording {
                        let _ = crate::platform::selection::external_foreground_id();
                    }
                    let over_shell = !recording
                        && crate::platform::selection::is_shell_or_tray_point(cur.0, cur.1);
                    if over_shell || !sm.on_gesture_button_down(cur, "right", recording) {
                        emit_all(sm.on_rbutton_down(cur, recording));
                    }
                } else if !rbtn && prev_rbtn {
                    if sm.is_gesture_active() && sm.gesture_button_is("right") {
                        let (moved, acts) = sm.on_gesture_button_up(cur, recording);
                        emit_all(acts);
                        if !moved && !recording {
                            on_event(InputAction::OutsideClick);
                        }
                    } else {
                        emit_all(sm.on_rbutton_up(recording));
                    }
                }
                if mbtn && !prev_mbtn {
                    let _ = sm.on_gesture_button_down(cur, "middle", recording);
                } else if !mbtn
                    && prev_mbtn
                    && sm.is_gesture_active()
                    && sm.gesture_button_is("middle")
                {
                    let (_, acts) = sm.on_gesture_button_up(cur, recording);
                    emit_all(acts);
                }
                prev_lbtn = lbtn;
                prev_rbtn = rbtn;
                prev_mbtn = mbtn;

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

                // Only a single modifier can trigger a tap or hold. Multi-key
                // chords are already marked contaminated by the state machine.
                let any_other_key = change > 0 || (mods.len() == 1
                    && ((0u16..=53).any(down) || (64u16..=126).any(down)));

                // Synthetic copy uses Command+C. Do not swallow unrelated
                // screenshot shortcuts during the clipboard recovery interval.
                let suppressed = recording || (is_synthetic_input_suppressed()
                    && (mods.contains(&"super") || down(8)));
                // A counter works with both the read-only tap and snapshot fallback.
                let ctrl_down = mods.contains(&"ctrl");
                let count = hd_scroll_count();
                if scroll_count != count {
                    if ctrl_down || ctrl_was_down {
                        emit_all(sm.on_ctrl_scroll());
                    }
                    if !recording {
                        on_event(InputAction::ScrollWheel);
                    }
                }
                scroll_count = count;
                ctrl_was_down = ctrl_down;
                let acts = sm.on_poll_keys(
                    &mods,
                    any_other_key,
                    esc,
                    space,
                    |hkey| key_to_macos_code(hkey).is_some_and(down),
                    now,
                    suppressed,
                );
                emit_all(acts);
            }
        })
    {
        crate::core::log::warn("input", &format!("Cannot start macOS listener: {err}"));
        crate::platform::send_notification("HoverDict", "无法启动快捷键监听，请重启应用");
    }
}
