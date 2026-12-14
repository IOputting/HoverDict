use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowRect, KillTimer,
    SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG,
    MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};

const LLKHF_INJECTED_FLAG: u32 = 0x0000_0010;
const LLMHF_INJECTED_FLAG: u32 = 0x0000_0001;

use super::{
    is_hotkey_recording, is_synthetic_input_suppressed, parse_hotkey, pure_modifier_hotkey,
    InputAction, ListenerConfig, LISTENER_CFG_VER,
};

fn key_to_vk(key: &str) -> Option<u32> {
    if key.len() == 1 {
        let b = key.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some((b - b'a' + 0x41) as u32);
        }
        if b.is_ascii_digit() {
            return Some(b as u32);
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

fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk as u16,
        VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LWIN
            | VK_RWIN
    )
}

struct HookState {
    cfg: Arc<Mutex<ListenerConfig>>,
    snap: ListenerConfig,
    local_ver: u64,
    tx: mpsc::Sender<InputAction>,
    timer_id: usize,

    lbtn: bool,
    rbtn: bool,
    cur_pos: (i32, i32),
    down_pos: (i32, i32),
    last_click_pos: (i32, i32),
    down_on_text: bool,
    down_fg_hwnd: isize,
    down_fg_rect: (i32, i32, i32, i32),
    last_click_up: Instant,
    last_mouse_move: Instant,
    last_selection_gesture: Instant,

    down_vks: HashSet<u32>,
    last_fire: HashMap<String, Instant>,
    active_hotkeys: HashSet<String>,

    hover_since: Option<Instant>,
    hover_contaminated: bool,
    hover_triggered: bool,
    hover_none_armed: bool,
    hover_none_anchor: (i32, i32),

    sel_mod_down: bool,
    sel_mod_contaminated: bool,
    sel_mod_since: Option<Instant>,
}

impl HookState {
    fn sync_cfg(&mut self) {
        let cur_ver = LISTENER_CFG_VER.load(Ordering::Acquire);
        if cur_ver != self.local_ver {
            self.snap = self.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.local_ver = cur_ver;
            self.sync_timer();
        }
    }

    fn emit(&self, act: InputAction) {
        let _ = self.tx.send(act);
    }

    fn active_mods(&self) -> Vec<&'static str> {
        let has = |vk: u16| self.down_vks.contains(&(vk as u32));
        let mut mods: Vec<&'static str> = Vec::new();
        if has(VK_MENU) || has(VK_LMENU) || has(VK_RMENU) {
            mods.push("alt");
        }
        if has(VK_CONTROL) || has(VK_LCONTROL) || has(VK_RCONTROL) {
            mods.push("ctrl");
        }
        if has(VK_SHIFT) || has(VK_LSHIFT) || has(VK_RSHIFT) {
            mods.push("shift");
        }
        if has(VK_LWIN) || has(VK_RWIN) {
            mods.push("super");
        }
        mods.sort_unstable();
        mods
    }

    fn has_non_modifier_key(&self) -> bool {
        self.down_vks.iter().any(|&vk| !is_modifier_vk(vk))
    }

    /// Reconcile `down_vks` against OS key state on key-down events so a missed `WM_KEYUP`
    /// (e.g. after UAC, Task Manager focus, or Win+L) never permanently poisons modifier taps.
    fn prune_stale_vks(&mut self, current_vk: u32) {
        self.down_vks.retain(|&vk| {
            vk == current_vk || unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
        });
    }

    fn reset_mod_trackers(&mut self, contaminate: bool) {
        self.sel_mod_down = false;
        self.sel_mod_contaminated = contaminate;
        self.sel_mod_since = None;
        if self.hover_triggered {
            self.emit(InputAction::HoverRelease);
        }
        self.hover_since = None;
        self.hover_contaminated = contaminate;
        self.hover_triggered = false;
        self.sync_timer();
    }

    fn needs_timer(&self) -> bool {
        if self.hover_since.is_some() && !self.hover_contaminated && !self.hover_triggered {
            return true;
        }
        self.snap.enable_hover_lookup
            && self.snap.hover_modifier == "none"
            && self.hover_none_armed
            && !self.lbtn
            && !self.rbtn
            && self.down_vks.is_empty()
    }

    fn sync_timer(&mut self) {
        let want = self.needs_timer();
        if want && self.timer_id == 0 {
            self.timer_id = unsafe { SetTimer(std::ptr::null_mut(), 0, 40, None) };
        } else if !want && self.timer_id != 0 {
            unsafe {
                KillTimer(std::ptr::null_mut(), self.timer_id);
            }
            self.timer_id = 0;
        }
    }

    fn on_timer(&mut self) {
        self.sync_cfg();
        if is_hotkey_recording() || is_synthetic_input_suppressed() {
            self.reset_mod_trackers(true);
            return;
        }
        let now = Instant::now();
        let mods = self.active_mods();

        if self.snap.enable_hover_lookup && self.snap.hover_modifier == "none" {
            if self.lbtn || self.rbtn || !mods.is_empty() || self.has_non_modifier_key() {
                self.hover_none_armed = false;
                self.hover_none_anchor = self.cur_pos;
            } else if self.hover_none_armed
                && now.duration_since(self.last_mouse_move).as_millis() as u64
                    >= self.snap.hover_delay_ms.max(250)
            {
                self.hover_none_armed = false;
                self.hover_none_anchor = self.cur_pos;
                self.emit(InputAction::HoverTrigger);
            }
        } else if let Some(since) = self.hover_since {
            let sel_same_mod = self
                .snap
                .hotkeys
                .get("translate_selection")
                .and_then(|s| pure_modifier_hotkey(s))
                .map(|m| m == self.snap.hover_modifier)
                .unwrap_or(false);
            let recent_sel =
                sel_same_mod && now.duration_since(self.last_selection_gesture).as_millis() < 1500;
            let hold_ms = if recent_sel { 650 } else { 260 };
            if !self.hover_contaminated
                && !self.hover_triggered
                && now.duration_since(since).as_millis() as u64 >= hold_ms
                && now.duration_since(self.last_mouse_move).as_millis() as u64
                    >= self.snap.hover_delay_ms.max(150)
            {
                self.hover_triggered = true;
                self.emit(InputAction::HoverTrigger);
            }
        }
        self.sync_timer();
    }

    fn on_keyboard(&mut self, msg: u32, kb: &KBDLLHOOKSTRUCT) {
        // Ignore OS-injected synthetic keystrokes (e.g. HoverDict's own Ctrl+Insert copy probe)
        // at the kernel hook level so they can NEVER false-trigger selection or hover hotkeys.
        if (kb.flags & LLKHF_INJECTED_FLAG) != 0 {
            return;
        }
        self.sync_cfg();
        let vk = kb.vkCode;
        let is_down_ev = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up_ev = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if !is_down_ev && !is_up_ev {
            return;
        }

        let was_down = self.down_vks.contains(&vk);
        if is_down_ev {
            self.prune_stale_vks(vk);
            self.down_vks.insert(vk);
        } else {
            self.down_vks.remove(&vk);
        }

        if is_hotkey_recording() || is_synthetic_input_suppressed() {
            self.reset_mod_trackers(true);
            self.active_hotkeys = self.snap.hotkeys.keys().cloned().collect();
            return;
        }

        let now = Instant::now();
        let mods = self.active_mods();

        if vk == VK_ESCAPE as u32 && is_down_ev && !was_down {
            self.emit(InputAction::Dismiss);
        }

        if vk == VK_SPACE as u32 {
            if is_down_ev && !was_down && mods.is_empty() {
                self.emit(InputAction::OverlayPeek(true));
            } else if is_up_ev && was_down {
                self.emit(InputAction::OverlayPeek(false));
            }
        }

        // Global multi-key hotkeys (edge-triggered)
        for (action, spec) in &self.snap.hotkeys {
            let (hmods, hkey) = parse_hotkey(spec);
            if hkey.is_empty() {
                continue;
            }
            let pressed_now = key_to_vk(&hkey)
                .map(|target_vk| hmods == mods && self.down_vks.contains(&target_vk))
                .unwrap_or(false);
            if pressed_now {
                if !self.active_hotkeys.contains(action) {
                    self.active_hotkeys.insert(action.clone());
                    let ok = self
                        .last_fire
                        .get(action)
                        .map(|t| now.duration_since(*t).as_millis() > 350)
                        .unwrap_or(true);
                    if ok {
                        self.last_fire.insert(action.clone(), now);
                        self.emit(InputAction::Hotkey(action.clone()));
                    }
                }
            } else {
                self.active_hotkeys.remove(action);
            }
        }

        let any_other = self.has_non_modifier_key();
        if is_down_ev && !is_modifier_vk(vk) {
            self.sel_mod_contaminated = true;
            self.hover_contaminated = true;
        }

        // Single-modifier selection translation hotkey (e.g. "Ctrl" / "Alt" / "Shift")
        let sel_single_mod = self
            .snap
            .hotkeys
            .get("translate_selection")
            .and_then(|s| pure_modifier_hotkey(s));
        if let Some(target_mod) = sel_single_mod {
            let pure_sel_mod = !self.lbtn && !self.rbtn && mods.len() == 1 && mods[0] == target_mod;
            if pure_sel_mod {
                if !self.sel_mod_down {
                    self.sel_mod_down = true;
                    self.sel_mod_contaminated = any_other;
                    self.sel_mod_since = Some(now);
                } else if any_other {
                    self.sel_mod_contaminated = true;
                }
            } else if self.sel_mod_down {
                if mods.is_empty() && !self.lbtn && !self.rbtn {
                    let short_tap = self
                        .sel_mod_since
                        .map(|t| now.duration_since(t).as_millis() <= 650)
                        .unwrap_or(false);
                    if !self.sel_mod_contaminated
                        && !self.hover_triggered
                        && !any_other
                        && short_tap
                    {
                        let ok = self
                            .last_fire
                            .get("translate_selection")
                            .map(|t| now.duration_since(*t).as_millis() > 350)
                            .unwrap_or(true);
                        if ok {
                            self.last_fire.insert("translate_selection".into(), now);
                            self.emit(InputAction::SelectionHotkeyTap);
                        }
                    }
                    self.sel_mod_down = false;
                    self.sel_mod_contaminated = false;
                    self.sel_mod_since = None;
                } else {
                    self.sel_mod_contaminated = true;
                }
            }
        } else {
            self.sel_mod_down = false;
            self.sel_mod_contaminated = false;
            self.sel_mod_since = None;
        }

        // Hover lookup modifier tracking
        if self.snap.enable_hover_lookup && self.snap.hover_modifier == "none" {
            if !mods.is_empty() || any_other {
                self.hover_none_armed = false;
                self.hover_none_anchor = self.cur_pos;
            }
            self.hover_since = None;
            self.hover_contaminated = false;
            self.hover_triggered = false;
        } else {
            let pure_hover = self.snap.enable_hover_lookup
                && !self.lbtn
                && !self.rbtn
                && mods.len() == 1
                && mods[0] == self.snap.hover_modifier;
            if pure_hover {
                if self.hover_since.is_none() {
                    self.hover_since = Some(now);
                    self.hover_contaminated = any_other;
                    self.hover_triggered = false;
                } else if any_other {
                    self.hover_contaminated = true;
                }
            } else {
                if self.hover_triggered {
                    self.emit(InputAction::HoverRelease);
                }
                self.hover_since = None;
                self.hover_contaminated = false;
                self.hover_triggered = false;
            }
        }
        self.sync_timer();
    }

    fn on_mouse(&mut self, msg: u32, ms: &MSLLHOOKSTRUCT) {
        if (ms.flags & LLMHF_INJECTED_FLAG) != 0 {
            return;
        }
        self.sync_cfg();
        let now = Instant::now();
        let pt = ms.pt;

        if msg == WM_MOUSEMOVE {
            if (pt.x - self.cur_pos.0).abs() + (pt.y - self.cur_pos.1).abs() > 2 {
                self.last_mouse_move = now;
                self.cur_pos = (pt.x, pt.y);
                if (pt.x - self.hover_none_anchor.0).abs() + (pt.y - self.hover_none_anchor.1).abs()
                    >= 5
                {
                    self.hover_none_armed = true;
                }
                if self.lbtn && !self.down_on_text && crate::platform::selection::is_text_cursor() {
                    self.down_on_text = true;
                }
                self.sync_timer();
            }
            return;
        }

        if is_hotkey_recording() {
            if msg == WM_LBUTTONDOWN {
                self.lbtn = true;
            } else if msg == WM_LBUTTONUP {
                self.lbtn = false;
            } else if msg == WM_RBUTTONDOWN {
                self.rbtn = true;
            }
            self.reset_mod_trackers(true);
            return;
        }

        match msg {
            WM_LBUTTONDOWN => {
                self.lbtn = true;
                self.cur_pos = (pt.x, pt.y);
                self.down_pos = (pt.x, pt.y);
                self.down_on_text = crate::platform::selection::is_text_cursor();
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
                self.hover_none_armed = false;
                self.hover_none_anchor = (pt.x, pt.y);
                self.reset_mod_trackers(true);
                self.emit(InputAction::OutsideClick);
            }
            WM_LBUTTONUP => {
                let was_down = self.lbtn;
                self.lbtn = false;
                self.cur_pos = (pt.x, pt.y);
                if was_down && self.snap.enable_mouse_selection {
                    let dist = (pt.x - self.down_pos.0).abs() + (pt.y - self.down_pos.1).abs();
                    let click_gap =
                        (pt.x - self.last_click_pos.0).abs() + (pt.y - self.last_click_pos.1).abs();
                    let is_dbl =
                        now.duration_since(self.last_click_up).as_millis() < 450 && click_gap <= 10;
                    self.last_click_up = now;
                    self.last_click_pos = (pt.x, pt.y);

                    let mut window_moved = false;
                    let fg = unsafe { GetForegroundWindow() };
                    if self.down_fg_hwnd != 0 && (fg as isize) == self.down_fg_hwnd {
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
                    let mods = self.active_mods();
                    let ctrl_or_alt_held = mods.iter().any(|&m| m != "shift");
                    let on_text = self.down_on_text || crate::platform::selection::is_text_cursor();
                    if !window_moved && !ctrl_or_alt_held && (dist >= 10 || is_dbl) {
                        self.last_selection_gesture = now;
                        self.emit(InputAction::SelectionGesture {
                            is_multi_click: is_dbl && dist < 10,
                            started_on_text: on_text,
                            drag_span: Some([self.down_pos.0, self.down_pos.1, pt.x, pt.y]),
                        });
                    }
                }
                self.sync_timer();
            }
            WM_RBUTTONDOWN => {
                self.rbtn = true;
                self.hover_none_armed = false;
                self.hover_none_anchor = (pt.x, pt.y);
                self.reset_mod_trackers(true);
                self.emit(InputAction::OutsideClick);
            }
            WM_RBUTTONUP => {
                self.rbtn = false;
                self.sync_timer();
            }
            _ => {}
        }
    }
}

thread_local! {
    static HOOK_STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

unsafe extern "system" fn keyboard_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let kb = &*(lparam as *const KBDLLHOOKSTRUCT);
        HOOK_STATE.with(|cell| {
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
        HOOK_STATE.with(|cell| {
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
            let now = Instant::now();
            let state = HookState {
                cfg,
                snap,
                local_ver,
                tx,
                timer_id: 0,
                lbtn: false,
                rbtn: false,
                cur_pos: (0, 0),
                down_pos: (0, 0),
                last_click_pos: (0, 0),
                down_on_text: false,
                down_fg_hwnd: 0,
                down_fg_rect: (0, 0, 0, 0),
                last_click_up: now - std::time::Duration::from_secs(10),
                last_mouse_move: now - std::time::Duration::from_secs(10),
                last_selection_gesture: now - std::time::Duration::from_secs(10),
                down_vks: HashSet::new(),
                last_fire: HashMap::new(),
                active_hotkeys: HashSet::new(),
                hover_since: None,
                hover_contaminated: false,
                hover_triggered: false,
                hover_none_armed: true,
                hover_none_anchor: (0, 0),
                sel_mod_down: false,
                sel_mod_contaminated: false,
                sel_mod_since: None,
            };
            HOOK_STATE.with(|cell| {
                *cell.borrow_mut() = Some(state);
            });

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

                HOOK_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.sync_timer();
                    }
                });

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_TIMER {
                        HOOK_STATE.with(|cell| {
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
