use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::state_machine::InputStateMachine;
use super::{
    is_hotkey_recording, is_synthetic_input_suppressed, InputAction, ListenerConfig,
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
            let snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut local_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
            let mut sm = InputStateMachine::new(snap, Instant::now());
            let mut down_pid = 0;
            let mut prev_lbtn = false;
            let mut prev_rbtn = false;

            let emit_all = |acts: Vec<InputAction>| {
                for act in acts {
                    on_event(act);
                }
            };

            loop {
                std::thread::sleep(std::time::Duration::from_millis(16));
                let now = Instant::now();
                let cur_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
                if cur_ver != local_ver {
                    let next = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    sm.update_config(next);
                    local_ver = cur_ver;
                }

                let lbtn = btn_state(COMBINED, 0);
                let rbtn = btn_state(COMBINED, 1);
                let esc = key_state(COMBINED, 53);
                let space = key_state(COMBINED, 49);
                let recording = is_hotkey_recording();
                let flags = flags_state(COMBINED);
                let ctrl_or_alt_held = (flags & ((1 << 18) | (1 << 19) | (1 << 20))) != 0;

                let cur = crate::platform::cursor::query_pointer_fast().unwrap_or((0, 0));
                if !recording {
                    sm.on_mouse_move(cur, now, || false);
                }

                if lbtn && !prev_lbtn {
                    down_pid = crate::platform::apple::pid();
                    emit_all(sm.on_lbutton_down(cur, false, recording));
                } else if !lbtn && prev_lbtn {
                    let switched = down_pid == 0 || down_pid != crate::platform::apple::pid();
                    emit_all(sm.on_lbutton_up(cur, now, switched, false, ctrl_or_alt_held, recording));
                }
                if rbtn && !prev_rbtn {
                    emit_all(sm.on_rbutton_down(cur, recording));
                } else if !rbtn && prev_rbtn {
                    emit_all(sm.on_rbutton_up(recording));
                }
                prev_lbtn = lbtn;
                prev_rbtn = rbtn;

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

                // Avoid scanning all CGEventSourceKeyState IPC calls every 16ms at idle;
                // `any_other_key` is only needed to cancel modifier-only tap detection.
                let any_other_key = if mods.is_empty() {
                    false
                } else {
                    (0u16..=53).any(|kc| key_state(COMBINED, kc))
                        || (64u16..=126).any(|kc| key_state(COMBINED, kc))
                };

                let suppressed = recording || is_synthetic_input_suppressed();
                let acts = sm.on_poll_keys(
                    &mods,
                    any_other_key,
                    esc,
                    space,
                    |hkey| key_to_macos_code(hkey).is_some_and(|kc| key_state(COMBINED, kc)),
                    now,
                    suppressed,
                );
                emit_all(acts);
            }
        })
        .ok();
}
