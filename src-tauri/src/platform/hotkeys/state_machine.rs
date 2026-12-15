//! Pure, OS-independent input state machine for Windows low-level keyboard/mouse hooks.
//! Decoupled from Win32 APIs so timing, modifier contamination, stale-key pruning, and
//! selection/hover race conditions can be unit-tested deterministically on all platforms.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::{parse_hotkey, pure_modifier_hotkey, InputAction, ListenerConfig};

pub const VK_SHIFT: u32 = 0x10;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_MENU: u32 = 0x12;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_SPACE: u32 = 0x20;
pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;

pub fn key_to_vk(key: &str) -> Option<u32> {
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

pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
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

pub struct WinInputStateMachine {
    pub snap: ListenerConfig,
    pub lbtn: bool,
    pub rbtn: bool,
    pub cur_pos: (i32, i32),
    pub down_pos: (i32, i32),
    pub last_click_pos: (i32, i32),
    pub down_on_text: bool,
    pub last_click_up: Instant,
    pub last_mouse_move: Instant,
    pub last_selection_gesture: Instant,

    pub down_vks: HashSet<u32>,
    pub last_fire: HashMap<String, Instant>,
    pub active_hotkeys: HashSet<String>,

    pub hover_since: Option<Instant>,
    pub hover_contaminated: bool,
    pub hover_triggered: bool,
    pub hover_none_armed: bool,
    pub hover_none_anchor: (i32, i32),

    pub sel_mod_down: bool,
    pub sel_mod_contaminated: bool,
    pub sel_mod_since: Option<Instant>,
}

impl WinInputStateMachine {
    pub fn new(snap: ListenerConfig, now: Instant) -> Self {
        let past = now.checked_sub(Duration::from_secs(10)).unwrap_or(now);
        Self {
            snap,
            lbtn: false,
            rbtn: false,
            cur_pos: (0, 0),
            down_pos: (0, 0),
            last_click_pos: (0, 0),
            down_on_text: false,
            last_click_up: past,
            last_mouse_move: past,
            last_selection_gesture: past,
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
        }
    }

    pub fn update_config(&mut self, snap: ListenerConfig) {
        self.snap = snap;
    }

    pub fn active_mods(&self) -> Vec<&'static str> {
        let has = |vk: u32| self.down_vks.contains(&vk);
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

    fn reset_mod_trackers(&mut self, contaminate: bool, out: &mut Vec<InputAction>) {
        self.sel_mod_down = false;
        self.sel_mod_contaminated = contaminate;
        self.sel_mod_since = None;
        if self.hover_triggered {
            out.push(InputAction::HoverRelease);
        }
        self.hover_since = None;
        self.hover_contaminated = contaminate;
        self.hover_triggered = false;
    }

    pub fn needs_timer(&self) -> bool {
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

    pub fn on_timer(&mut self, now: Instant, suppressed: bool) -> Vec<InputAction> {
        let mut out = Vec::new();
        if suppressed {
            self.reset_mod_trackers(true, &mut out);
            return out;
        }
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
                out.push(InputAction::HoverTrigger);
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
                out.push(InputAction::HoverTrigger);
            }
        }
        out
    }

    pub fn on_key(
        &mut self,
        vk: u32,
        is_down: bool,
        now: Instant,
        suppressed: bool,
        is_vk_live: impl Fn(u32) -> bool,
    ) -> Vec<InputAction> {
        let mut out = Vec::new();
        let was_down = self.down_vks.contains(&vk);
        if is_down {
            // Reconcile `down_vks` against OS key state on key-down events so a missed `WM_KEYUP`
            // (e.g. after UAC, Task Manager focus, or Win+L) never permanently poisons modifier taps.
            self.down_vks.retain(|&k| k == vk || is_vk_live(k));
            self.down_vks.insert(vk);
        } else {
            self.down_vks.remove(&vk);
        }

        if suppressed {
            self.reset_mod_trackers(true, &mut out);
            self.active_hotkeys = self.snap.hotkeys.keys().cloned().collect();
            return out;
        }

        let mods = self.active_mods();

        if vk == VK_ESCAPE && is_down && !was_down {
            out.push(InputAction::Dismiss);
        }

        if vk == VK_SPACE {
            if is_down && !was_down && mods.is_empty() {
                out.push(InputAction::OverlayPeek(true));
            } else if !is_down && was_down {
                out.push(InputAction::OverlayPeek(false));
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
                        out.push(InputAction::Hotkey(action.clone()));
                    }
                }
            } else {
                self.active_hotkeys.remove(action);
            }
        }

        let any_other = self.has_non_modifier_key();
        if is_down && !is_modifier_vk(vk) {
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
            let pure_sel_mod =
                !self.lbtn && !self.rbtn && mods.len() == 1 && mods[0] == target_mod;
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
                            out.push(InputAction::SelectionHotkeyTap);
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
                    out.push(InputAction::HoverRelease);
                }
                self.hover_since = None;
                self.hover_contaminated = false;
                self.hover_triggered = false;
            }
        }

        out
    }

    pub fn on_mouse_move(
        &mut self,
        pos: (i32, i32),
        now: Instant,
        is_text_cursor: impl Fn() -> bool,
    ) -> bool {
        if (pos.0 - self.cur_pos.0).abs() + (pos.1 - self.cur_pos.1).abs() > 2 {
            self.last_mouse_move = now;
            self.cur_pos = pos;
            if (pos.0 - self.hover_none_anchor.0).abs() + (pos.1 - self.hover_none_anchor.1).abs()
                >= 5
            {
                self.hover_none_armed = true;
            }
            if self.lbtn && !self.down_on_text && is_text_cursor() {
                self.down_on_text = true;
            }
            return true;
        }
        false
    }

    pub fn on_lbutton_down(
        &mut self,
        pos: (i32, i32),
        on_text: bool,
        recording: bool,
    ) -> Vec<InputAction> {
        let mut out = Vec::new();
        self.lbtn = true;
        if recording {
            self.reset_mod_trackers(true, &mut out);
            return out;
        }
        self.cur_pos = pos;
        self.down_pos = pos;
        self.down_on_text = on_text;
        self.hover_none_armed = false;
        self.hover_none_anchor = pos;
        self.reset_mod_trackers(true, &mut out);
        out.push(InputAction::OutsideClick);
        out
    }

    pub fn on_lbutton_up(
        &mut self,
        pos: (i32, i32),
        now: Instant,
        window_moved: bool,
        on_text_now: bool,
        recording: bool,
    ) -> Vec<InputAction> {
        let mut out = Vec::new();
        let was_down = self.lbtn;
        self.lbtn = false;
        if recording {
            self.reset_mod_trackers(true, &mut out);
            return out;
        }
        self.cur_pos = pos;
        if was_down && self.snap.enable_mouse_selection {
            let dist = (pos.0 - self.down_pos.0).abs() + (pos.1 - self.down_pos.1).abs();
            let click_gap =
                (pos.0 - self.last_click_pos.0).abs() + (pos.1 - self.last_click_pos.1).abs();
            let is_dbl =
                now.duration_since(self.last_click_up).as_millis() < 450 && click_gap <= 10;
            self.last_click_up = now;
            self.last_click_pos = pos;

            let mods = self.active_mods();
            let ctrl_or_alt_held = mods.iter().any(|&m| m != "shift");
            let on_text = self.down_on_text || on_text_now;
            if !window_moved && !ctrl_or_alt_held && (dist >= 10 || is_dbl) {
                self.last_selection_gesture = now;
                out.push(InputAction::SelectionGesture {
                    is_multi_click: is_dbl && dist < 10,
                    started_on_text: on_text,
                    drag_span: Some([self.down_pos.0, self.down_pos.1, pos.0, pos.1]),
                });
            }
        }
        out
    }

    pub fn on_rbutton_down(&mut self, pos: (i32, i32), recording: bool) -> Vec<InputAction> {
        let mut out = Vec::new();
        self.rbtn = true;
        if recording {
            self.reset_mod_trackers(true, &mut out);
            return out;
        }
        self.hover_none_armed = false;
        self.hover_none_anchor = pos;
        self.reset_mod_trackers(true, &mut out);
        out.push(InputAction::OutsideClick);
        out
    }

    pub fn on_rbutton_up(&mut self, recording: bool) -> Vec<InputAction> {
        let mut out = Vec::new();
        self.rbtn = false;
        if recording {
            self.reset_mod_trackers(true, &mut out);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_cfg() -> ListenerConfig {
        let mut hotkeys = HashMap::new();
        hotkeys.insert("toggle_mini".into(), "Ctrl+Alt+N".into());
        hotkeys.insert("translate_selection".into(), "Ctrl".into());
        hotkeys.insert("ocr_translate".into(), "Ctrl+Shift+Z".into());
        ListenerConfig {
            hotkeys,
            enable_mouse_selection: true,
            enable_hover_lookup: true,
            hover_modifier: "ctrl".into(),
            hover_delay_ms: 350,
        }
    }

    #[test]
    fn short_ctrl_tap_triggers_selection_hotkey() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);

        let a1 = sm.on_key(VK_LCONTROL, true, t0, false, |_| true);
        assert!(a1.is_empty());
        assert!(sm.needs_timer());

        let t1 = t0 + Duration::from_millis(120);
        let a2 = sm.on_key(VK_LCONTROL, false, t1, false, |_| false);
        assert_eq!(a2, vec![InputAction::SelectionHotkeyTap]);
        assert!(!sm.needs_timer());
    }

    #[test]
    fn ctrl_c_combo_contaminates_and_blocks_selection_tap_and_hover() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);
        let vk_c = key_to_vk("c").unwrap();

        sm.on_key(VK_LCONTROL, true, t0, false, |_| true);
        sm.on_key(vk_c, true, t0 + Duration::from_millis(40), false, |_| true);
        sm.on_key(vk_c, false, t0 + Duration::from_millis(90), false, |_| true);

        // Even if Ctrl stays held past hover delay, contamination must block HoverTrigger
        let timer_acts = sm.on_timer(t0 + Duration::from_millis(500), false);
        assert!(timer_acts.is_empty());

        // Releasing Ctrl must not fire SelectionHotkeyTap either
        let rel_acts = sm.on_key(
            VK_LCONTROL,
            false,
            t0 + Duration::from_millis(180),
            false,
            |_| false,
        );
        assert!(rel_acts.is_empty());
    }

    #[test]
    fn stale_vk_pruned_after_missed_keyup_prevents_permanent_lockup() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);
        let vk_a = key_to_vk("a").unwrap();

        // Simulate a key 'A' that went down before UAC/Win+L and never got a WM_KEYUP
        sm.on_key(vk_a, true, t0, false, |_| true);
        assert!(sm.down_vks.contains(&vk_a));

        // Later, user taps Ctrl; OS reports VK_A is no longer physically down
        let t1 = t0 + Duration::from_secs(2);
        sm.on_key(VK_LCONTROL, true, t1, false, |vk| vk == VK_LCONTROL);
        assert!(!sm.down_vks.contains(&vk_a));

        let t2 = t1 + Duration::from_millis(100);
        let acts = sm.on_key(VK_LCONTROL, false, t2, false, |_| false);
        assert_eq!(acts, vec![InputAction::SelectionHotkeyTap]);
    }

    #[test]
    fn long_ctrl_hold_triggers_hover_and_suppresses_selection_tap_on_release() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);

        sm.on_key(VK_LCONTROL, true, t0, false, |_| true);
        // Before 260ms hold threshold: no hover yet
        assert!(sm
            .on_timer(t0 + Duration::from_millis(200), false)
            .is_empty());

        // At 300ms (mouse has been still > 350ms since init): HoverTrigger fires
        let acts = sm.on_timer(t0 + Duration::from_millis(300), false);
        assert_eq!(acts, vec![InputAction::HoverTrigger]);

        // Releasing Ctrl emits HoverRelease and NOT SelectionHotkeyTap
        let rel = sm.on_key(
            VK_LCONTROL,
            false,
            t0 + Duration::from_millis(400),
            false,
            |_| false,
        );
        assert_eq!(rel, vec![InputAction::HoverRelease]);
    }

    #[test]
    fn recent_selection_gesture_extends_hover_hold_threshold_avoiding_race() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);

        // User drags to select text
        let down = sm.on_lbutton_down((100, 100), true, false);
        assert_eq!(down, vec![InputAction::OutsideClick]);
        let up = sm.on_lbutton_up(
            (220, 100),
            t0 + Duration::from_millis(80),
            false,
            true,
            false,
        );
        assert!(matches!(
            up.as_slice(),
            [InputAction::SelectionGesture {
                is_multi_click: false,
                started_on_text: true,
                ..
            }]
        ));

        // Immediately presses Ctrl after selection
        let t_ctrl = t0 + Duration::from_millis(150);
        sm.on_key(VK_LCONTROL, true, t_ctrl, false, |_| true);

        // At +400ms (past normal 260ms, below extended 650ms): hover must NOT steal the tap
        assert!(sm
            .on_timer(t_ctrl + Duration::from_millis(400), false)
            .is_empty());

        // Releasing Ctrl at +420ms fires SelectionHotkeyTap cleanly
        let rel = sm.on_key(
            VK_LCONTROL,
            false,
            t_ctrl + Duration::from_millis(420),
            false,
            |_| false,
        );
        assert_eq!(rel, vec![InputAction::SelectionHotkeyTap]);
    }

    #[test]
    fn hover_none_mode_arms_on_move_and_triggers_after_delay() {
        let t0 = Instant::now();
        let mut cfg = default_cfg();
        cfg.hover_modifier = "none".into();
        cfg.hover_delay_ms = 300;
        let mut sm = WinInputStateMachine::new(cfg, t0);

        // Disarm via click, then move >= 5px to re-arm
        sm.on_lbutton_down((10, 10), false, false);
        sm.on_lbutton_up((10, 10), t0 + Duration::from_millis(20), false, false, false);
        assert!(!sm.hover_none_armed);

        let t_move = t0 + Duration::from_millis(50);
        assert!(sm.on_mouse_move((30, 30), t_move, || false));
        assert!(sm.hover_none_armed);
        assert!(sm.needs_timer());

        // Too early
        assert!(sm
            .on_timer(t_move + Duration::from_millis(200), false)
            .is_empty());
        // After delay
        assert_eq!(
            sm.on_timer(t_move + Duration::from_millis(320), false),
            vec![InputAction::HoverTrigger]
        );
        // Should disarm until next >= 5px move
        assert!(!sm.hover_none_armed);
    }

    #[test]
    fn drag_window_move_does_not_emit_selection_gesture_but_double_click_does() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);

        // Dragging a window titlebar (window_moved = true) must not emit SelectionGesture
        sm.on_lbutton_down((100, 100), false, false);
        let acts = sm.on_lbutton_up(
            (300, 120),
            t0 + Duration::from_millis(100),
            true,
            false,
            false,
        );
        assert!(acts.is_empty());

        // Double click at same spot within 450ms emits multi-click SelectionGesture
        let t1 = t0 + Duration::from_secs(1);
        sm.on_lbutton_down((50, 50), true, false);
        let first_up = sm.on_lbutton_up((50, 50), t1, false, true, false);
        assert!(first_up.is_empty());

        sm.on_lbutton_down((52, 51), true, false);
        let second_up = sm.on_lbutton_up(
            (52, 51),
            t1 + Duration::from_millis(180),
            false,
            true,
            false,
        );
        assert_eq!(
            second_up,
            vec![InputAction::SelectionGesture {
                is_multi_click: true,
                started_on_text: true,
                drag_span: Some([52, 51, 52, 51]),
            }]
        );
    }

    #[test]
    fn multi_key_hotkey_is_edge_triggered_and_debounced() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);
        let vk_z = key_to_vk("z").unwrap();

        sm.on_key(VK_LCONTROL, true, t0, false, |_| true);
        sm.on_key(VK_LSHIFT, true, t0, false, |_| true);
        let fire1 = sm.on_key(vk_z, true, t0 + Duration::from_millis(10), false, |_| true);
        assert_eq!(fire1, vec![InputAction::Hotkey("ocr_translate".into())]);

        // Key repeat while held must not re-fire
        let repeat = sm.on_key(vk_z, true, t0 + Duration::from_millis(80), false, |_| true);
        assert!(repeat.is_empty());

        // Release and re-press within 350ms is debounced
        sm.on_key(vk_z, false, t0 + Duration::from_millis(100), false, |_| true);
        let debounced = sm.on_key(vk_z, true, t0 + Duration::from_millis(200), false, |_| true);
        assert!(debounced.is_empty());

        // Release and re-press after > 350ms fires again
        sm.on_key(vk_z, false, t0 + Duration::from_millis(300), false, |_| true);
        let fire2 = sm.on_key(vk_z, true, t0 + Duration::from_millis(400), false, |_| true);
        assert_eq!(fire2, vec![InputAction::Hotkey("ocr_translate".into())]);
    }

    #[test]
    fn space_peeks_overlay_and_escape_dismisses() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);

        assert_eq!(
            sm.on_key(VK_SPACE, true, t0, false, |_| true),
            vec![InputAction::OverlayPeek(true)]
        );
        assert_eq!(
            sm.on_key(VK_SPACE, false, t0 + Duration::from_millis(50), false, |_| false),
            vec![InputAction::OverlayPeek(false)]
        );
        assert_eq!(
            sm.on_key(VK_ESCAPE, true, t0 + Duration::from_millis(100), false, |_| true),
            vec![InputAction::Dismiss]
        );
    }

    #[test]
    fn suppressed_mode_blocks_emissions_and_resets_trackers() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);

        sm.on_key(VK_LCONTROL, true, t0, false, |_| true);
        assert_eq!(
            sm.on_timer(t0 + Duration::from_millis(300), false),
            vec![InputAction::HoverTrigger]
        );

        // Entering suppressed/recording mode emits HoverRelease and blocks further actions
        let sup = sm.on_key(VK_ESCAPE, true, t0 + Duration::from_millis(350), true, |_| true);
        assert_eq!(sup, vec![InputAction::HoverRelease]);
        assert!(sm
            .on_timer(t0 + Duration::from_millis(700), true)
            .is_empty());
    }

    #[test]
    fn right_click_dismisses_and_config_update_applies() {
        let t0 = Instant::now();
        let mut sm = WinInputStateMachine::new(default_cfg(), t0);

        assert_eq!(
            sm.on_rbutton_down((40, 40), false),
            vec![InputAction::OutsideClick]
        );
        assert!(sm.rbtn);
        assert!(sm.on_rbutton_up(false).is_empty());
        assert!(!sm.rbtn);

        let mut next_cfg = default_cfg();
        next_cfg.enable_hover_lookup = false;
        sm.update_config(next_cfg);
        assert!(!sm.snap.enable_hover_lookup);
    }
}
