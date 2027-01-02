use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_RWIN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowRect, KillTimer,
    PostThreadMessageW, SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER,
};

use super::state_machine::win_keys::WinKeyMap;
use super::state_machine::InputStateMachine;
use super::{
    is_hotkey_recording, is_synthetic_input_suppressed, InputAction, ListenerConfig,
    HOVERDICT_SYNTHETIC_EXTRA_INFO, LISTENER_CFG_VER,
};

const LLKHF_INJECTED_FLAG: u32 = 0x0000_0010;
const LLMHF_INJECTED_FLAG: u32 = 0x0000_0001;
const WM_REPLAY_MOUSE: u32 = WM_APP + 1;
const REPLAY_BTN_RIGHT: usize = 1;
const REPLAY_BTN_MIDDLE: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MouseHookOutcome {
    Pass,
    Suppress,
    SuppressAndReplay(&'static str),
}

struct HookAdapter {
    cfg: Arc<Mutex<ListenerConfig>>,
    local_ver: u64,
    tx: mpsc::Sender<InputAction>,
    timer_id: usize,
    down_fg_hwnd: isize,
    down_fg_rect: (i32, i32, i32, i32),
    gesture_btn_active: Option<&'static str>,
    sm: InputStateMachine,
}

fn send_synthetic_mouse_click(btn: &str) {
    let (down_flag, up_flag) = match btn {
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    };
    let make = |flags: u32| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: HOVERDICT_SYNTHETIC_EXTRA_INFO,
            },
        },
    };
    let inputs = [make(down_flag), make(up_flag)];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

#[test]
fn ctrl_zoom_hook_accepts_both_wheels_and_injected_touchpad_deltas() {
    use super::state_machine::win_keys::VK_LCONTROL;
    use std::time::Duration;

    for (msg, delta, flags) in [
        (WM_MOUSEWHEEL, 120_i16, 0),
        (WM_MOUSEWHEEL, -120, 0),
        (WM_MOUSEHWHEEL, 1, LLMHF_INJECTED_FLAG),
    ] {
        let snap = ListenerConfig {
            hotkeys: [("translate_selection".into(), "Ctrl".into())].into(),
            enable_mouse_selection: true,
            enable_hover_lookup: true,
            hover_modifier: "ctrl".into(),
            selection_hold_ms: 0,
            hover_hold_ms: 0,
            hover_delay_ms: 350,
            enable_mouse_gestures: false,
            gesture_button: "right".into(),
            gesture_min_distance_px: 60,
            gesture_actions: Default::default(),
        };
        let now = Instant::now();
        let (tx, rx) = mpsc::channel();
        let mut adapter = HookAdapter {
            cfg: Arc::new(Mutex::new(snap.clone())),
            local_ver: 0,
            tx,
            timer_id: 0,
            down_fg_hwnd: 0,
            down_fg_rect: (0, 0, 0, 0),
            gesture_btn_active: None,
            sm: InputStateMachine::new(snap, now),
        };
        // SAFETY: MSLLHOOKSTRUCT only contains integer fields and a POINT.
        let mut mouse: MSLLHOOKSTRUCT = unsafe { std::mem::zeroed() };
        mouse.mouseData = (delta as u32) << 16;
        mouse.flags = flags;
        adapter.on_mouse(msg, &mouse);
        assert_eq!(rx.try_recv().ok(), Some(InputAction::ScrollWheel));
        adapter.sm.on_key::<WinKeyMap>(VK_LCONTROL, true, now, false, |_| true, None, false);
        assert!(adapter.sm.needs_timer());
        adapter.on_mouse(msg, &mouse);
        assert!(!adapter.sm.needs_timer());
        assert!(adapter.sm.on_timer::<WinKeyMap>(now + Duration::from_secs(1), false).is_empty());
        assert_eq!(rx.try_recv().ok(), Some(InputAction::ScrollWheel));
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn gesture_short_click_replays_after_hook_borrow_and_drag_emits_gesture() {
    let mut actions = std::collections::HashMap::new();
    actions.insert("R".into(), "toggle_hover_free".into());
    let snap = ListenerConfig {
        hotkeys: Default::default(),
        enable_mouse_selection: false,
        enable_hover_lookup: true,
        hover_modifier: "ctrl".into(),
        selection_hold_ms: 0,
        hover_hold_ms: 0,
        hover_delay_ms: 350,
        enable_mouse_gestures: true,
        gesture_button: "right".into(),
        gesture_min_distance_px: 50,
        gesture_actions: actions,
    };
    let now = Instant::now();
    let (tx, rx) = mpsc::channel();
    let mut adapter = HookAdapter {
        cfg: Arc::new(Mutex::new(snap.clone())),
        local_ver: LISTENER_CFG_VER.load(Ordering::Acquire),
        tx,
        timer_id: 0,
        down_fg_hwnd: 0,
        down_fg_rect: (0, 0, 0, 0),
        gesture_btn_active: None,
        sm: InputStateMachine::new(snap, now),
    };
    let make_mouse = |x: i32, y: i32, flags: u32, extra: usize| {
        // SAFETY: MSLLHOOKSTRUCT only contains integer fields and a POINT.
        let mut ms: MSLLHOOKSTRUCT = unsafe { std::mem::zeroed() };
        ms.pt.x = x;
        ms.pt.y = y;
        ms.flags = flags;
        ms.dwExtraInfo = extra;
        ms
    };

    // Short right-click: returns SuppressAndReplay so SendInput runs AFTER RefCell borrow ends.
    assert_eq!(
        adapter.on_mouse(WM_RBUTTONDOWN, &make_mouse(100, 100, 0, 0)),
        MouseHookOutcome::Suppress
    );
    assert_eq!(
        adapter.on_mouse(WM_RBUTTONUP, &make_mouse(104, 102, 0, 0)),
        MouseHookOutcome::SuppressAndReplay("right")
    );
    assert!(matches!(rx.try_recv(), Ok(InputAction::OutsideClick)));

    // HoverDict's own synthetic replayed right-click (tagged with HOVERDICT_SYNTHETIC_EXTRA_INFO)
    // must pass through untouched so it never loops.
    assert_eq!(
        adapter.on_mouse(
            WM_RBUTTONDOWN,
            &make_mouse(104, 102, LLMHF_INJECTED_FLAG, HOVERDICT_SYNTHETIC_EXTRA_INFO)
        ),
        MouseHookOutcome::Pass
    );
    assert_eq!(
        adapter.on_mouse(
            WM_RBUTTONUP,
            &make_mouse(104, 102, LLMHF_INJECTED_FLAG, HOVERDICT_SYNTHETIC_EXTRA_INFO)
        ),
        MouseHookOutcome::Pass
    );

    // Right-drag gesture: suppresses without replaying and emits MouseGesture.
    assert_eq!(
        adapter.on_mouse(WM_RBUTTONDOWN, &make_mouse(100, 100, 0, 0)),
        MouseHookOutcome::Suppress
    );
    assert_eq!(
        adapter.on_mouse(WM_MOUSEMOVE, &make_mouse(200, 100, 0, 0)),
        MouseHookOutcome::Pass
    );
    assert_eq!(
        adapter.on_mouse(WM_RBUTTONUP, &make_mouse(200, 100, 0, 0)),
        MouseHookOutcome::Suppress
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(InputAction::MouseGesture { ref action, start_pos: Some((100, 100)) }) if action == "toggle_hover_free"
    ));
}

#[test]
fn third_party_injected_hotkeys_work_while_hoverdict_copy_probe_is_ignored() {
    use super::state_machine::win_keys::{
        VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_MENU, VK_SHIFT,
    };

    let snap = ListenerConfig {
        hotkeys: [
            ("toggle_mini".into(), "Ctrl+Alt+N".into()),
            ("lookup_selection".into(), "Ctrl+Shift+F9".into()),
        ]
        .into(),
        enable_mouse_selection: false,
        enable_hover_lookup: false,
        hover_modifier: "ctrl".into(),
        selection_hold_ms: 0,
        hover_hold_ms: 0,
        hover_delay_ms: 350,
        enable_mouse_gestures: false,
        gesture_button: "right".into(),
        gesture_min_distance_px: 60,
        gesture_actions: Default::default(),
    };
    let (tx, rx) = mpsc::channel();
    let mut adapter = HookAdapter {
        cfg: Arc::new(Mutex::new(snap.clone())),
        local_ver: LISTENER_CFG_VER.load(Ordering::Acquire),
        tx,
        timer_id: 0,
        down_fg_hwnd: 0,
        down_fg_rect: (0, 0, 0, 0),
        gesture_btn_active: None,
        sm: InputStateMachine::new(snap, Instant::now()),
    };
    let make_kb = |vk: u32, extra: usize| {
        // SAFETY: KBDLLHOOKSTRUCT only contains integer fields.
        let mut kb: KBDLLHOOKSTRUCT = unsafe { std::mem::zeroed() };
        kb.vkCode = vk;
        kb.flags = LLKHF_INJECTED_FLAG;
        kb.dwExtraInfo = extra;
        kb
    };

    // 1. Third-party Quicker-style Ctrl+Shift+F9 (generic or L-side VKs) triggers lookup_selection
    adapter.on_keyboard_inner(WM_KEYDOWN, &make_kb(VK_CONTROL, 0), false, false);
    adapter.on_keyboard_inner(WM_KEYDOWN, &make_kb(VK_SHIFT, 0), false, false);
    adapter.on_keyboard_inner(WM_KEYDOWN, &make_kb(0x78, 0), false, false);
    adapter.on_keyboard_inner(WM_KEYUP, &make_kb(0x78, 0), false, false);
    adapter.on_keyboard_inner(WM_KEYUP, &make_kb(VK_SHIFT, 0), false, false);
    adapter.on_keyboard_inner(WM_KEYUP, &make_kb(VK_CONTROL, 0), false, false);
    assert!(matches!(
        rx.try_recv(),
        Ok(InputAction::Hotkey(ref s)) if s == "lookup_selection"
    ));

    // 2. Third-party Quicker-style Ctrl+Alt+N (WM_SYSKEYDOWN when Alt is held) triggers toggle_mini
    adapter.on_keyboard_inner(WM_KEYDOWN, &make_kb(VK_LCONTROL, 0), false, false);
    adapter.on_keyboard_inner(WM_SYSKEYDOWN, &make_kb(VK_MENU, 0), false, false);
    adapter.on_keyboard_inner(WM_SYSKEYDOWN, &make_kb(0x4E, 0), false, false);
    adapter.on_keyboard_inner(WM_SYSKEYUP, &make_kb(0x4E, 0), false, false);
    adapter.on_keyboard_inner(WM_KEYUP, &make_kb(VK_MENU, 0), false, false);
    adapter.on_keyboard_inner(WM_KEYUP, &make_kb(VK_LCONTROL, 0), false, false);
    assert!(matches!(
        rx.try_recv(),
        Ok(InputAction::Hotkey(ref s)) if s == "toggle_mini"
    ));

    // 3. HoverDict's own synthetic probe (dwExtraInfo == HOVERDICT_SYNTHETIC_EXTRA_INFO) is ignored
    adapter.on_keyboard_inner(
        WM_KEYDOWN,
        &make_kb(VK_LCONTROL, HOVERDICT_SYNTHETIC_EXTRA_INFO),
        false,
        false,
    );
    adapter.on_keyboard_inner(
        WM_KEYDOWN,
        &make_kb(VK_LMENU, HOVERDICT_SYNTHETIC_EXTRA_INFO),
        false,
        false,
    );
    adapter.on_keyboard_inner(
        WM_KEYDOWN,
        &make_kb(0x4E, HOVERDICT_SYNTHETIC_EXTRA_INFO),
        false,
        false,
    );
    assert!(rx.try_recv().is_err());

    // 4. Injected events during HoverDict's own suppression window are also ignored
    adapter.on_keyboard_inner(WM_KEYDOWN, &make_kb(VK_LCONTROL, 0), false, true);
    adapter.on_keyboard_inner(WM_KEYDOWN, &make_kb(VK_LSHIFT, 0), false, true);
    adapter.on_keyboard_inner(WM_KEYDOWN, &make_kb(0x78, 0), false, true);
    assert!(rx.try_recv().is_err());
}

impl HookAdapter {
    fn sync_cfg(&mut self) {
        let cur_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
        if cur_ver != self.local_ver {
            let snap = self.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.sm.update_config(snap);
            self.local_ver = cur_ver;
            self.sync_timer();
        }
    }

    fn emit_all(&self, actions: Vec<InputAction>) {
        for act in actions {
            let _ = self.tx.send(act);
        }
    }

    fn sync_timer(&mut self) {
        let want = self.sm.needs_timer();
        if want && self.timer_id == 0 {
            // SAFETY: Called exclusively on the dedicated Windows hook message-loop thread.
            self.timer_id = unsafe { SetTimer(std::ptr::null_mut(), 0, 40, None) };
        } else if !want && self.timer_id != 0 {
            // SAFETY: `self.timer_id` was created by `SetTimer` on this same thread.
            unsafe {
                KillTimer(std::ptr::null_mut(), self.timer_id);
            }
            self.timer_id = 0;
        }
    }

    fn on_timer(&mut self) {
        self.sync_cfg();
        let suppressed = is_hotkey_recording();
        let acts = self.sm.on_timer::<WinKeyMap>(Instant::now(), suppressed);
        self.emit_all(acts);
        self.sync_timer();
    }

    fn on_keyboard(&mut self, msg: u32, kb: &KBDLLHOOKSTRUCT) {
        self.on_keyboard_inner(
            msg,
            kb,
            is_hotkey_recording(),
            is_synthetic_input_suppressed(),
        );
    }

    fn on_keyboard_inner(
        &mut self,
        msg: u32,
        kb: &KBDLLHOOKSTRUCT,
        recording: bool,
        synthetic_suppressed: bool,
    ) {
        let is_injected = (kb.flags & LLKHF_INJECTED_FLAG) != 0;
        // Ignore HoverDict's own synthetic keystrokes (e.g. Ctrl+Insert / Ctrl+C copy probes)
        // while allowing third-party shortcut/automation tools (Quicker, AutoHotkey, PowerToys)
        // to trigger HoverDict global hotkeys normally.
        if is_injected
            && (kb.dwExtraInfo == HOVERDICT_SYNTHETIC_EXTRA_INFO || synthetic_suppressed)
        {
            return;
        }
        self.sync_cfg();
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if !is_down && !is_up {
            return;
        }
        // Only suppress real user keystrokes during hotkey recording; HoverDict's own
        // injected copy-probe keys are already filtered above via `is_injected`.
        let suppressed = recording;
        let acts = self.sm.on_key::<WinKeyMap>(
            kb.vkCode,
            is_down,
            Instant::now(),
            suppressed,
            |vk| {
                // Fast SendInput batches from third-party tools (Quicker/AHK) deliver
                // modifier-down and key-down before GetAsyncKeyState updates asynchronously;
                // trust our own tracked down_codes for injected events.
                if is_injected {
                    return true;
                }
                // SAFETY: `GetAsyncKeyState` is a stateless Win32 query safe for any virtual key code.
                unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
            },
            None,
            false,
        );
        self.emit_all(acts);
        self.sync_timer();
    }

    fn on_mouse(&mut self, msg: u32, ms: &MSLLHOOKSTRUCT) -> MouseHookOutcome {
        // Precision touchpads may inject wheel messages. They can cancel an
        // existing physical Ctrl hold, but never synthesize a new trigger.
        if matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
            if ms.mouseData >> 16 != 0 {
                if self.sm.ctrl_held::<WinKeyMap>() {
                    let acts = self.sm.on_ctrl_scroll();
                    self.emit_all(acts);
                    self.sync_timer();
                }
                if !is_hotkey_recording() {
                    let _ = self.tx.send(InputAction::ScrollWheel);
                }
            }
            return MouseHookOutcome::Pass;
        }
        if (ms.flags & LLMHF_INJECTED_FLAG) != 0
            && ms.dwExtraInfo == HOVERDICT_SYNTHETIC_EXTRA_INFO
        {
            return MouseHookOutcome::Pass;
        }
        self.sync_cfg();
        let now = Instant::now();
        let pos = (ms.pt.x, ms.pt.y);

        if msg == WM_MOUSEMOVE {
            if self.sm.is_gesture_active() {
                self.sm.on_gesture_move(pos);
            }
            if self
                .sm
                .on_mouse_move(pos, now, crate::platform::selection::is_text_cursor)
            {
                self.sync_timer();
            }
            return MouseHookOutcome::Pass;
        }

        let recording = is_hotkey_recording();
        match msg {
            WM_LBUTTONDOWN => {
                if !recording {
                    // Snapshot the current external foreground BEFORE Windows activates
                    // Shell_TrayWnd / NotifyIconOverflowWindow on taskbar clicks.
                    let _ = crate::platform::selection::external_foreground_id();
                    // SAFETY: Standard Win32 foreground window geometry snapshot.
                    let fg = unsafe { GetForegroundWindow() };
                    self.down_fg_hwnd = fg as isize;
                    let mut rc = RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    if !fg.is_null() && unsafe { GetWindowRect(fg, &mut rc) } != 0 {
                        self.down_fg_rect = (rc.left, rc.top, rc.right, rc.bottom);
                    } else {
                        self.down_fg_rect = (0, 0, 0, 0);
                    }
                }
                let on_text = if recording {
                    false
                } else {
                    crate::platform::selection::is_text_cursor()
                };
                let acts = self.sm.on_lbutton_down(pos, on_text, recording);
                self.emit_all(acts);
                self.sync_timer();
            }
            WM_LBUTTONUP => {
                let mut window_moved = false;
                if !recording && self.down_fg_hwnd != 0 {
                    // SAFETY: Standard Win32 foreground window geometry comparison.
                    let fg = unsafe { GetForegroundWindow() };
                    if (fg as isize) == self.down_fg_hwnd {
                        let mut rc = RECT {
                            left: 0,
                            top: 0,
                            right: 0,
                            bottom: 0,
                        };
                        if unsafe { GetWindowRect(fg, &mut rc) } != 0
                            && (rc.left, rc.top, rc.right, rc.bottom) != self.down_fg_rect
                        {
                            window_moved = true;
                        }
                    }
                }
                let on_text_now = if recording {
                    false
                } else {
                    crate::platform::selection::is_text_cursor()
                };
                // Query live modifier key state instead of cached `down_codes`, which can
                // become stale if a modifier was released over an elevated (UAC/Admin) window.
                let ctrl_or_alt_held = unsafe {
                    (GetAsyncKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_MENU as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_LWIN as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_RWIN as i32) as u16 & 0x8000) != 0
                };
                let acts = self.sm.on_lbutton_up(
                    pos,
                    now,
                    window_moved,
                    on_text_now,
                    ctrl_or_alt_held,
                    recording,
                );
                self.emit_all(acts);
                self.sync_timer();
            }
            WM_RBUTTONDOWN => {
                if !recording {
                    // Snapshot external foreground BEFORE Windows activates Shell_TrayWnd on
                    // taskbar/tray right-clicks.
                    let _ = crate::platform::selection::external_foreground_id();
                }
                let over_shell = !recording
                    && crate::platform::selection::is_shell_or_tray_point(pos.0, pos.1);
                if !over_shell && self.sm.on_gesture_button_down(pos, "right", recording) {
                    self.gesture_btn_active = Some("right");
                    self.sync_timer();
                    return MouseHookOutcome::Suppress;
                }
                if !recording && !over_shell {
                    let _ = self.tx.send(InputAction::ExternalGestureAnchor(pos));
                }
                let acts = self.sm.on_rbutton_down(pos, recording);
                self.emit_all(acts);
                self.sync_timer();
            }
            WM_RBUTTONUP => {
                if self.gesture_btn_active == Some("right") {
                    self.gesture_btn_active = None;
                    let (moved, acts) = self.sm.on_gesture_button_up(pos, recording);
                    self.emit_all(acts);
                    if !moved {
                        if !recording {
                            let _ = self.tx.send(InputAction::OutsideClick);
                        }
                        self.sync_timer();
                        return MouseHookOutcome::SuppressAndReplay("right");
                    }
                    self.sync_timer();
                    return MouseHookOutcome::Suppress;
                }
                let acts = self.sm.on_rbutton_up(recording);
                self.emit_all(acts);
                self.sync_timer();
            }
            WM_MBUTTONDOWN => {
                if self.sm.on_gesture_button_down(pos, "middle", recording) {
                    self.gesture_btn_active = Some("middle");
                    self.sync_timer();
                    return MouseHookOutcome::Suppress;
                }
                if !recording {
                    let _ = self.tx.send(InputAction::ExternalGestureAnchor(pos));
                }
            }
            WM_MBUTTONUP if self.gesture_btn_active == Some("middle") => {
                self.gesture_btn_active = None;
                let (moved, acts) = self.sm.on_gesture_button_up(pos, recording);
                self.emit_all(acts);
                self.sync_timer();
                if !moved {
                    return MouseHookOutcome::SuppressAndReplay("middle");
                }
                return MouseHookOutcome::Suppress;
            }
            _ => {}
        }
        MouseHookOutcome::Pass
    }
}

thread_local! {
    static HOOK_ADAPTER: RefCell<Option<HookAdapter>> = const { RefCell::new(None) };
}

unsafe extern "system" fn keyboard_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let kb = &*(lparam as *const KBDLLHOOKSTRUCT);
        HOOK_ADAPTER.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut() {
                let Some(st) = guard.as_mut() else { return };
                st.on_keyboard(wparam as u32, kb);
            }
        });
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let mut outcome = MouseHookOutcome::Pass;
    if code >= 0 && lparam != 0 {
        let msg = wparam as u32;
        let ms = &*(lparam as *const MSLLHOOKSTRUCT);
        if !matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL)
            && (ms.flags & LLMHF_INJECTED_FLAG) != 0
            && ms.dwExtraInfo == HOVERDICT_SYNTHETIC_EXTRA_INFO
        {
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        HOOK_ADAPTER.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut() {
                let Some(st) = guard.as_mut() else { return };
                outcome = st.on_mouse(msg, ms);
            }
        });
    }
    match outcome {
        MouseHookOutcome::Pass => CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam),
        MouseHookOutcome::Suppress => 1,
        MouseHookOutcome::SuppressAndReplay(btn) => {
            // Post replay to the hook thread's message queue instead of calling SendInput
            // synchronously inside WH_MOUSE_LL: synchronous SendInput contends with Windows'
            // Raw Input Thread (which is blocked waiting for this hook to return), causing a
            // ~200-300ms context-menu delay on Desktop/Explorer and other apps.
            let btn_code = match btn {
                "middle" => REPLAY_BTN_MIDDLE,
                _ => REPLAY_BTN_RIGHT,
            };
            let _ = PostThreadMessageW(GetCurrentThreadId(), WM_REPLAY_MOUSE, btn_code, 0);
            1
        }
    }
}

pub fn start_input_listener<F>(cfg: Arc<Mutex<ListenerConfig>>, on_event: F)
where
    F: Fn(InputAction) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<InputAction>();
    let _ = std::thread::Builder::new()
        .name("hoverdict-win-dispatch".into())
        .spawn(move || {
            while let Ok(act) = rx.recv() {
                on_event(act);
            }
        });

    let _ = std::thread::Builder::new()
        .name("hoverdict-win-hooks".into())
        .spawn(move || {
            let snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let local_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
            let adapter = HookAdapter {
                cfg,
                local_ver,
                tx,
                timer_id: 0,
                down_fg_hwnd: 0,
                down_fg_rect: (0, 0, 0, 0),
                gesture_btn_active: None,
                sm: InputStateMachine::new(snap, Instant::now()),
            };
            HOOK_ADAPTER.with(|cell| {
                *cell.borrow_mut() = Some(adapter);
            });

            // SAFETY: Hooks are installed and pumped on this dedicated Win32 message-loop thread,
            // and unhooked before the thread exits.
            unsafe {
                let kh = SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(keyboard_hook_proc),
                    std::ptr::null_mut(),
                    0,
                );
                let mh = SetWindowsHookExW(
                    WH_MOUSE_LL,
                    Some(mouse_hook_proc),
                    std::ptr::null_mut(),
                    0,
                );

                HOOK_ADAPTER.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.sync_timer();
                    }
                });

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_REPLAY_MOUSE {
                        let btn = match msg.wParam {
                            REPLAY_BTN_MIDDLE => "middle",
                            _ => "right",
                        };
                        send_synthetic_mouse_click(btn);
                        continue;
                    }
                    if msg.message == WM_TIMER {
                        HOOK_ADAPTER.with(|cell| {
                            if let Ok(mut guard) = cell.try_borrow_mut() {
                                let Some(st) = guard.as_mut() else { return };
                                st.on_timer();
                            }
                        });
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                if !kh.is_null() {
                    UnhookWindowsHookEx(kh);
                }
                if !mh.is_null() {
                    UnhookWindowsHookEx(mh);
                }
            }
        });
}
