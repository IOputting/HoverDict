use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowRect, KillTimer,
    SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG,
    MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};

use super::state_machine::win_keys::WinKeyMap;
use super::state_machine::InputStateMachine;
use super::{
    is_hotkey_recording, is_synthetic_input_suppressed, InputAction, ListenerConfig,
    LISTENER_CFG_VER,
};

const LLKHF_INJECTED_FLAG: u32 = 0x0000_0010;
const LLMHF_INJECTED_FLAG: u32 = 0x0000_0001;

struct HookAdapter {
    cfg: Arc<Mutex<ListenerConfig>>,
    local_ver: u64,
    tx: mpsc::Sender<InputAction>,
    timer_id: usize,
    down_fg_hwnd: isize,
    down_fg_rect: (i32, i32, i32, i32),
    sm: InputStateMachine,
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
        let suppressed = is_hotkey_recording() || is_synthetic_input_suppressed();
        let acts = self.sm.on_timer::<WinKeyMap>(Instant::now(), suppressed);
        self.emit_all(acts);
        self.sync_timer();
    }

    fn on_keyboard(&mut self, msg: u32, kb: &KBDLLHOOKSTRUCT) {
        // Ignore OS-injected synthetic keystrokes (e.g. HoverDict's own Ctrl+Insert copy probe)
        // at the kernel hook level so they can NEVER false-trigger selection or hover hotkeys.
        if (kb.flags & LLKHF_INJECTED_FLAG) != 0 {
            return;
        }
        self.sync_cfg();
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if !is_down && !is_up {
            return;
        }
        let suppressed = is_hotkey_recording() || is_synthetic_input_suppressed();
        let acts = self.sm.on_key::<WinKeyMap>(
            kb.vkCode,
            is_down,
            Instant::now(),
            suppressed,
            |vk| {
                // SAFETY: `GetAsyncKeyState` is a stateless Win32 query safe for any virtual key code.
                unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
            },
            None,
            false,
        );
        self.emit_all(acts);
        self.sync_timer();
    }

    fn on_mouse(&mut self, msg: u32, ms: &MSLLHOOKSTRUCT) {
        if (ms.flags & LLMHF_INJECTED_FLAG) != 0 {
            return;
        }
        self.sync_cfg();
        let now = Instant::now();
        let pos = (ms.pt.x, ms.pt.y);

        if msg == WM_MOUSEMOVE {
            if self
                .sm
                .on_mouse_move(pos, now, crate::platform::selection::is_text_cursor)
            {
                self.sync_timer();
            }
            return;
        }

        let recording = is_hotkey_recording();
        match msg {
            WM_LBUTTONDOWN => {
                if !recording {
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
                let ctrl_or_alt_held = self
                    .sm
                    .active_mods::<WinKeyMap>()
                    .iter()
                    .any(|&m| m != "shift");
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
                let acts = self.sm.on_rbutton_down(pos, recording);
                self.emit_all(acts);
                self.sync_timer();
            }
            WM_RBUTTONUP => {
                let acts = self.sm.on_rbutton_up(recording);
                self.emit_all(acts);
                self.sync_timer();
            }
            _ => {}
        }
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
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.on_keyboard(wparam as u32, kb);
            }
        });
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let ms = &*(lparam as *const MSLLHOOKSTRUCT);
        HOOK_ADAPTER.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.on_mouse(wparam as u32, ms);
            }
        });
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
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
                    if msg.message == WM_TIMER {
                        HOOK_ADAPTER.with(|cell| {
                            if let Some(st) = cell.borrow_mut().as_mut() {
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
