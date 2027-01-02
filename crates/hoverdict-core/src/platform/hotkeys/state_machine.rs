//! Pure, OS-independent input state machine shared by Windows low-level hooks,
//! Linux evdev listeners, and macOS CoreGraphics polling.
//! Decoupled from OS APIs so timing, modifier contamination, stale-key pruning, and
//! selection/hover race conditions are unit-tested deterministically on all platforms.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::{parse_hotkey, pure_modifier_hotkey, InputAction, ListenerConfig};

#[cfg(any(target_os = "windows", target_os = "linux", test))]
pub trait KeyMap {
    fn key_to_code(key: &str) -> Option<u32>;
    fn modifier_name(code: u32) -> Option<&'static str>;
    fn is_escape(code: u32) -> bool;
    fn is_space(code: u32) -> bool;
    fn is_modifier(code: u32) -> bool {
        Self::modifier_name(code).is_some()
    }
}

#[cfg(any(target_os = "windows", test))]
pub mod win_keys {
    use super::KeyMap;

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

    pub struct WinKeyMap;

    impl KeyMap for WinKeyMap {
        fn key_to_code(key: &str) -> Option<u32> {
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
                "space" => VK_SPACE,
                "enter" => 0x0D,
                "tab" => 0x09,
                "esc" | "escape" => VK_ESCAPE,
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

        fn modifier_name(code: u32) -> Option<&'static str> {
            match code {
                VK_CONTROL | VK_LCONTROL | VK_RCONTROL => Some("ctrl"),
                VK_MENU | VK_LMENU | VK_RMENU => Some("alt"),
                VK_SHIFT | VK_LSHIFT | VK_RSHIFT => Some("shift"),
                VK_LWIN | VK_RWIN => Some("super"),
                _ => None,
            }
        }

        fn is_escape(code: u32) -> bool {
            code == VK_ESCAPE
        }

        fn is_space(code: u32) -> bool {
            code == VK_SPACE
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub mod evdev_keys {
    use super::KeyMap;
    use std::collections::HashMap;
    use std::time::Instant;

    pub const KEY_ESC: u32 = 1;
    pub const KEY_SPACE: u32 = 57;
    pub const KEY_LEFTCTRL: u32 = 29;
    pub const KEY_RIGHTCTRL: u32 = 97;
    pub const KEY_LEFTSHIFT: u32 = 42;
    pub const KEY_RIGHTSHIFT: u32 = 54;
    pub const KEY_LEFTALT: u32 = 56;
    pub const KEY_RIGHTALT: u32 = 100;
    pub const KEY_LEFTMETA: u32 = 125;
    pub const KEY_RIGHTMETA: u32 = 126;

    pub struct EvdevKeyMap;

    impl KeyMap for EvdevKeyMap {
        fn key_to_code(key: &str) -> Option<u32> {
            Some(match key {
                "a" => 30, "b" => 48, "c" => 46, "d" => 32, "e" => 18, "f" => 33, "g" => 34, "h" => 35,
                "i" => 23, "j" => 36, "k" => 37, "l" => 38, "m" => 50, "n" => 49, "o" => 24, "p" => 25,
                "q" => 16, "r" => 19, "s" => 31, "t" => 20, "u" => 22, "v" => 47, "w" => 17, "x" => 45,
                "y" => 21, "z" => 44,
                "0" => 11, "1" => 2, "2" => 3, "3" => 4, "4" => 5, "5" => 6, "6" => 7, "7" => 8, "8" => 9, "9" => 10,
                "space" => KEY_SPACE, "enter" => 28, "tab" => 15, "esc" | "escape" => KEY_ESC,
                "f1" => 59, "f2" => 60, "f3" => 61, "f4" => 62, "f5" => 63, "f6" => 64,
                "f7" => 65, "f8" => 66, "f9" => 67, "f10" => 68, "f11" => 87, "f12" => 88,
                _ => return None,
            })
        }

        fn modifier_name(code: u32) -> Option<&'static str> {
            match code {
                KEY_LEFTCTRL | KEY_RIGHTCTRL => Some("ctrl"),
                KEY_LEFTALT | KEY_RIGHTALT => Some("alt"),
                KEY_LEFTSHIFT | KEY_RIGHTSHIFT => Some("shift"),
                KEY_LEFTMETA | KEY_RIGHTMETA => Some("super"),
                _ => None,
            }
        }

        fn is_escape(code: u32) -> bool {
            code == KEY_ESC
        }

        fn is_space(code: u32) -> bool {
            code == KEY_SPACE
        }
    }

    /// Prune stale pressed keys (e.g. missed KEY_RELEASE across suspend/device reset):
    /// modifiers expire after 60s, non-modifiers after 15s.
    pub fn prune_stale_pressed_map(pressed: &mut HashMap<u16, Instant>, now: Instant) -> bool {
        let before = pressed.len();
        pressed.retain(|&code, ts| {
            if EvdevKeyMap::is_modifier(code as u32) {
                now.duration_since(*ts).as_secs() < 60
            } else {
                now.duration_since(*ts).as_secs() < 15
            }
        });
        pressed.len() != before
    }
}

const MOD_CTRL: u8 = 1 << 0;
const MOD_ALT: u8 = 1 << 1;
const MOD_SHIFT: u8 = 1 << 2;
const MOD_SUPER: u8 = 1 << 3;

fn mod_name_bit(name: &str) -> u8 {
    match name {
        "ctrl" => MOD_CTRL,
        "alt" => MOD_ALT,
        "shift" => MOD_SHIFT,
        "super" => MOD_SUPER,
        _ => 0,
    }
}

fn mods_to_mask(mods: &[&'static str]) -> u8 {
    let mut mask = 0u8;
    for &m in mods {
        mask |= mod_name_bit(m);
    }
    mask
}

struct ParsedHotkey {
    action: String,
    mod_mask: u8,
    key: String,
}

fn compile_hotkeys(hotkeys: &HashMap<String, String>) -> (Vec<ParsedHotkey>, u8) {
    let mut parsed = Vec::with_capacity(hotkeys.len());
    for (action, spec) in hotkeys {
        let (hmods, hkey) = parse_hotkey(spec);
        if !hkey.is_empty() {
            parsed.push(ParsedHotkey {
                action: action.clone(),
                mod_mask: mods_to_mask(&hmods),
                key: hkey,
            });
        }
    }
    let sel_single_mod = hotkeys
        .get("translate_selection")
        .and_then(|s| pure_modifier_hotkey(s))
        .map(mod_name_bit)
        .unwrap_or(0);
    (parsed, sel_single_mod)
}

pub struct InputStateMachine {
    snap: ListenerConfig,
    parsed_hotkeys: Vec<ParsedHotkey>,
    sel_single_mod_bit: u8,
    hover_mod_bit: u8,
    lbtn: bool,
    rbtn: bool,
    cur_pos: (i32, i32),
    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    down_pos: (i32, i32),
    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    last_click_pos: (i32, i32),
    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    down_on_text: bool,
    last_click_up: Instant,
    last_mouse_move: Instant,
    last_selection_gesture: Instant,

    #[cfg(any(target_os = "windows", target_os = "linux", test))]
    down_codes: HashSet<u32>,
    #[cfg(any(target_os = "macos", test))]
    poll_prev_esc: bool,
    #[cfg(any(target_os = "macos", test))]
    poll_prev_space: bool,
    #[cfg(any(target_os = "linux", test))]
    evdev_moved_px: i32,
    #[cfg(any(target_os = "linux", test))]
    evdev_down_at: Instant,
    #[cfg(any(target_os = "linux", test))]
    evdev_click_count: u8,
    #[cfg(any(target_os = "linux", test))]
    evdev_inter_click_moved: i32,
    #[cfg(any(target_os = "linux", test))]
    hover_none_moved: i32,

    last_fire: HashMap<String, Instant>,
    active_hotkeys: HashSet<String>,

    hover_since: Option<Instant>,
    hover_contaminated: bool,
    hover_triggered: bool,
    hover_none_armed: bool,
    hover_none_anchor: (i32, i32),

    modifier_chord: bool,
    sel_mod_down: bool,
    sel_mod_contaminated: bool,
    sel_mod_since: Option<Instant>,

    gesture_active: bool,
    gesture_strokes: [u8; 2],
    gesture_len: u8,
    gesture_moved: bool,
    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    gesture_start: (i32, i32),
    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    gesture_anchor: (i32, i32),
    #[cfg(any(target_os = "linux", test))]
    gesture_rel_dx: i32,
    #[cfg(any(target_os = "linux", test))]
    gesture_rel_dy: i32,
    #[cfg(any(target_os = "linux", test))]
    gesture_rel_total: i32,
}

impl InputStateMachine {
    pub fn new(snap: ListenerConfig, now: Instant) -> Self {
        let past = now.checked_sub(Duration::from_secs(10)).unwrap_or(now);
        let (parsed_hotkeys, sel_single_mod_bit) = compile_hotkeys(&snap.hotkeys);
        let hover_mod_bit = mod_name_bit(&snap.hover_modifier);
        Self {
            snap,
            parsed_hotkeys,
            sel_single_mod_bit,
            hover_mod_bit,
            lbtn: false,
            rbtn: false,
            cur_pos: (0, 0),
            #[cfg(any(target_os = "windows", target_os = "macos", test))]
            down_pos: (0, 0),
            #[cfg(any(target_os = "windows", target_os = "macos", test))]
            last_click_pos: (0, 0),
            #[cfg(any(target_os = "windows", target_os = "macos", test))]
            down_on_text: false,
            last_click_up: past,
            last_mouse_move: past,
            last_selection_gesture: past,
            #[cfg(any(target_os = "windows", target_os = "linux", test))]
            down_codes: HashSet::new(),
            #[cfg(any(target_os = "macos", test))]
            poll_prev_esc: false,
            #[cfg(any(target_os = "macos", test))]
            poll_prev_space: false,
            #[cfg(any(target_os = "linux", test))]
            evdev_moved_px: 0,
            #[cfg(any(target_os = "linux", test))]
            evdev_down_at: past,
            #[cfg(any(target_os = "linux", test))]
            evdev_click_count: 0,
            #[cfg(any(target_os = "linux", test))]
            evdev_inter_click_moved: 0,
            #[cfg(any(target_os = "linux", test))]
            hover_none_moved: 0,
            last_fire: HashMap::new(),
            active_hotkeys: HashSet::new(),
            hover_since: None,
            hover_contaminated: false,
            hover_triggered: false,
            hover_none_armed: true,
            hover_none_anchor: (0, 0),
            modifier_chord: false,
            sel_mod_down: false,
            sel_mod_contaminated: false,
            sel_mod_since: None,
            gesture_active: false,
            gesture_strokes: [0; 2],
            gesture_len: 0,
            gesture_moved: false,
            #[cfg(any(target_os = "windows", target_os = "macos", test))]
            gesture_start: (0, 0),
            #[cfg(any(target_os = "windows", target_os = "macos", test))]
            gesture_anchor: (0, 0),
            #[cfg(any(target_os = "linux", test))]
            gesture_rel_dx: 0,
            #[cfg(any(target_os = "linux", test))]
            gesture_rel_dy: 0,
            #[cfg(any(target_os = "linux", test))]
            gesture_rel_total: 0,
        }
    }

    pub fn update_config(&mut self, snap: ListenerConfig) {
        let was_none = self.snap.enable_hover_lookup && self.snap.hover_modifier == "none";
        let now_none = snap.enable_hover_lookup && snap.hover_modifier == "none";
        let (parsed_hotkeys, sel_single_mod_bit) = compile_hotkeys(&snap.hotkeys);
        self.hover_mod_bit = mod_name_bit(&snap.hover_modifier);
        self.parsed_hotkeys = parsed_hotkeys;
        self.sel_single_mod_bit = sel_single_mod_bit;
        self.snap = snap;
        if was_none != now_none {
            self.hover_none_armed = false;
            self.hover_none_anchor = self.cur_pos;
            #[cfg(any(target_os = "linux", test))]
            {
                self.hover_none_moved = 0;
            }
            self.hover_since = None;
            self.hover_contaminated = false;
            self.hover_triggered = false;
        }
        if !self.snap.enable_mouse_gestures {
            self.gesture_active = false;
            self.gesture_len = 0;
            self.gesture_moved = false;
        }
        self.rbtn = false;
    }

    pub fn gesture_button_is(&self, btn: &str) -> bool {
        self.snap.enable_mouse_gestures && self.snap.gesture_button == btn
    }

    pub fn is_gesture_active(&self) -> bool {
        self.gesture_active
    }

    fn push_gesture_stroke(&mut self, dir: u8) {
        let len = self.gesture_len as usize;
        if len > 0 && self.gesture_strokes[len - 1] == dir {
            return;
        }
        if len < self.gesture_strokes.len() {
            self.gesture_strokes[len] = dir;
            self.gesture_len += 1;
        }
    }

    fn finish_gesture_action(&mut self, start_pos: Option<(i32, i32)>) -> Option<InputAction> {
        let len = self.gesture_len as usize;
        if len == 0 {
            return None;
        }
        let pat = std::str::from_utf8(&self.gesture_strokes[..len]).ok()?;
        let act = self.snap.gesture_actions.get(pat)?;
        if act.is_empty() {
            None
        } else {
            Some(InputAction::MouseGesture {
                action: act.clone(),
                start_pos,
            })
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    pub fn on_gesture_button_down(&mut self, pos: (i32, i32), btn: &str, recording: bool) -> bool {
        if recording || !self.gesture_button_is(btn) {
            return false;
        }
        self.rbtn = false;
        self.gesture_active = true;
        self.gesture_start = pos;
        self.gesture_anchor = pos;
        self.gesture_len = 0;
        self.gesture_moved = false;
        self.hover_none_armed = false;
        self.hover_none_anchor = pos;
        true
    }

    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    pub fn on_gesture_move(&mut self, pos: (i32, i32)) {
        if !self.gesture_active {
            return;
        }
        let total_dist =
            (pos.0 - self.gesture_start.0).abs().max((pos.1 - self.gesture_start.1).abs());
        if total_dist >= 24 {
            self.gesture_moved = true;
        }
        let min_d = self.snap.gesture_min_distance_px.clamp(40, 200) as i32;
        let dx = pos.0 - self.gesture_anchor.0;
        let dy = pos.1 - self.gesture_anchor.1;
        let dom = dx.abs().max(dy.abs());
        let minor = dx.abs().min(dy.abs());
        // Require a clear directional turn on subsequent strokes so slightly curved
        // single-direction swipes (e.g. "R") don't spuriously append "D"/"U".
        let clear_turn = self.gesture_len == 0 || dom * 10 >= minor * 14;
        if dom >= min_d && clear_turn {
            let dir = if dx.abs() >= dy.abs() {
                if dx > 0 { b'R' } else { b'L' }
            } else if dy > 0 {
                b'D'
            } else {
                b'U'
            };
            self.push_gesture_stroke(dir);
            self.gesture_anchor = pos;
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    pub fn on_gesture_button_up(
        &mut self,
        pos: (i32, i32),
        recording: bool,
    ) -> (bool, Vec<InputAction>) {
        if !self.gesture_active {
            return (false, Vec::new());
        }
        self.on_gesture_move(pos);
        self.gesture_active = false;
        let moved = self.gesture_moved;
        // Eliminate the 24..min_d dead zone: if the user dragged at least 24px without
        // reaching `min_d`, still resolve the dominant single-stroke direction.
        if moved && self.gesture_len == 0 {
            let dx = pos.0 - self.gesture_start.0;
            let dy = pos.1 - self.gesture_start.1;
            if dx.abs().max(dy.abs()) >= 24 {
                let dir = if dx.abs() >= dy.abs() {
                    if dx > 0 { b'R' } else { b'L' }
                } else if dy > 0 {
                    b'D'
                } else {
                    b'U'
                };
                self.push_gesture_stroke(dir);
            }
        }
        let mut out = Vec::new();
        if !recording && moved {
            let start = self.gesture_start;
            if let Some(act) = self.finish_gesture_action(Some(start)) {
                out.push(act);
            }
        }
        self.gesture_len = 0;
        self.gesture_moved = false;
        (moved, out)
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn on_evdev_gesture_button(
        &mut self,
        btn: &str,
        is_down: bool,
        recording: bool,
    ) -> Vec<InputAction> {
        if is_down {
            if !recording && self.gesture_button_is(btn) {
                self.gesture_active = true;
                self.gesture_len = 0;
                self.gesture_moved = false;
                self.gesture_rel_dx = 0;
                self.gesture_rel_dy = 0;
                self.gesture_rel_total = 0;
                self.hover_none_armed = false;
                self.hover_none_moved = 0;
            }
            return Vec::new();
        }
        if !self.gesture_active {
            return Vec::new();
        }
        self.gesture_active = false;
        let mut out = Vec::new();
        if !recording && self.gesture_moved {
            if let Some(act) = self.finish_gesture_action(None) {
                out.push(act);
            }
        }
        self.gesture_len = 0;
        self.gesture_moved = false;
        self.gesture_rel_dx = 0;
        self.gesture_rel_dy = 0;
        self.gesture_rel_total = 0;
        out
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn on_evdev_gesture_motion(&mut self, dx: i32, dy: i32) {
        if !self.gesture_active {
            return;
        }
        self.gesture_rel_dx = self.gesture_rel_dx.saturating_add(dx);
        self.gesture_rel_dy = self.gesture_rel_dy.saturating_add(dy);
        self.gesture_rel_total = self
            .gesture_rel_total
            .saturating_add(dx.abs().saturating_add(dy.abs()));
        if self.gesture_rel_total >= 30 {
            self.gesture_moved = true;
        }
        // Evdev raw mouse deltas are typically ~1.5x screen pixels.
        let min_d = ((self.snap.gesture_min_distance_px.clamp(40, 200) as i32) * 3) / 2;
        if self.gesture_rel_dx.abs().max(self.gesture_rel_dy.abs()) >= min_d {
            let dir = if self.gesture_rel_dx.abs() >= self.gesture_rel_dy.abs() {
                if self.gesture_rel_dx > 0 { b'R' } else { b'L' }
            } else if self.gesture_rel_dy > 0 {
                b'D'
            } else {
                b'U'
            };
            self.push_gesture_stroke(dir);
            self.gesture_rel_dx = 0;
            self.gesture_rel_dy = 0;
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux", test))]
    fn active_mod_mask<M: KeyMap>(&self) -> u8 {
        let mut mask = 0u8;
        for &code in &self.down_codes {
            if let Some(name) = M::modifier_name(code) {
                mask |= mod_name_bit(name);
            }
        }
        mask
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn has_non_shift_mod<M: KeyMap>(&self) -> bool {
        (self.active_mod_mask::<M>() & !MOD_SHIFT) != 0
    }

    #[cfg(any(target_os = "windows", target_os = "linux", test))]
    fn has_non_modifier_key<M: KeyMap>(&self) -> bool {
        self.down_codes.iter().any(|&code| !M::is_modifier(code))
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

    fn update_sel_mod_tracker(
        &mut self,
        mod_mask: u8,
        any_other: bool,
        now: Instant,
        out: &mut Vec<InputAction>,
    ) {
        // Releasing one key of Ctrl+Shift must not arm a fresh Ctrl press.
        if mod_mask == 0 {
            self.modifier_chord = false;
        } else if mod_mask.count_ones() > 1 {
            self.modifier_chord = true;
        }
        let any_other = any_other || self.modifier_chord;
        let target_bit = self.sel_single_mod_bit;
        if target_bit != 0 {
            let pure_sel_mod = !self.lbtn && !self.rbtn && mod_mask == target_bit;
            if pure_sel_mod {
                if !self.sel_mod_down {
                    self.sel_mod_down = true;
                    self.sel_mod_contaminated = any_other;
                    self.sel_mod_since = Some(now);
                } else if any_other {
                    self.sel_mod_contaminated = true;
                }
            } else if self.sel_mod_down {
                if mod_mask == 0 && !self.lbtn && !self.rbtn {
                    // A shared key may be released before the hover timer fires
                    // (long hover delay or moving pointer). Never lose that selection.
                    let shared = self.snap.enable_hover_lookup && target_bit == self.hover_mod_bit;
                    let eligible = self.sel_mod_since.is_some_and(|t| {
                        let ms = now.duration_since(t).as_millis();
                        ms >= u128::from(self.snap.selection_hold_ms) && (shared || ms <= 650)
                    });
                    if !self.sel_mod_contaminated
                        && !self.hover_triggered
                        && !any_other
                        && eligible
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
    }

    fn update_hover_mod_tracker(
        &mut self,
        mod_mask: u8,
        any_other: bool,
        now: Instant,
        out: &mut Vec<InputAction>,
    ) {
        let any_other = any_other || self.modifier_chord;
        if self.snap.enable_hover_lookup && self.snap.hover_modifier == "none" {
            if mod_mask != 0 || any_other {
                self.hover_none_armed = false;
                self.hover_none_anchor = self.cur_pos;
                #[cfg(any(target_os = "linux", test))]
                {
                    self.hover_none_moved = 0;
                }
            }
            self.hover_since = None;
            self.hover_contaminated = false;
            self.hover_triggered = false;
        } else {
            let pure_hover = self.snap.enable_hover_lookup
                && self.hover_mod_bit != 0
                && !self.lbtn
                && !self.rbtn
                && mod_mask == self.hover_mod_bit;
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
    }

    fn tick_hover(
        &mut self,
        now: Instant,
        suppressed: bool,
        mod_mask: u8,
        any_other: bool,
    ) -> Vec<InputAction> {
        let mut out = Vec::new();
        if suppressed {
            self.reset_mod_trackers(true, &mut out);
            return out;
        }

        if self.snap.enable_hover_lookup && self.snap.hover_modifier == "none" {
            if self.lbtn || self.rbtn || mod_mask != 0 || any_other {
                self.hover_none_armed = false;
                self.hover_none_anchor = self.cur_pos;
                #[cfg(any(target_os = "linux", test))]
                {
                    self.hover_none_moved = 0;
                }
            } else if self.hover_none_armed
                && now.duration_since(self.last_mouse_move).as_millis() as u64
                    >= self.snap.hover_delay_ms.max(150)
            {
                self.hover_none_armed = false;
                self.hover_none_anchor = self.cur_pos;
                #[cfg(any(target_os = "linux", test))]
                {
                    self.hover_none_moved = 0;
                }
                out.push(InputAction::HoverTrigger);
            }
        } else if let Some(since) = self.hover_since {
            let sel_same_mod =
                self.sel_single_mod_bit != 0 && self.sel_single_mod_bit == self.hover_mod_bit;
            let recent_sel =
                sel_same_mod && now.duration_since(self.last_selection_gesture).as_millis() < 1500;
            let mut hold_ms = self.snap.hover_hold_ms.max(260);
            if recent_sel {
                hold_ms = hold_ms.max(650);
            }
            if sel_same_mod && self.snap.selection_hold_ms > 0 {
                hold_ms = hold_ms.max(self.snap.selection_hold_ms + 150);
            }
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

    #[cfg(any(target_os = "windows", test))]
    pub fn needs_timer(&self) -> bool {
        if self.hover_since.is_some() && !self.hover_contaminated && !self.hover_triggered {
            return true;
        }
        self.snap.enable_hover_lookup
            && self.snap.hover_modifier == "none"
            && self.hover_none_armed
            && !self.lbtn
            && !self.rbtn
            && self.down_codes.is_empty()
    }

    #[cfg(any(target_os = "windows", target_os = "linux", test))]
    pub fn on_timer<M: KeyMap>(&mut self, now: Instant, suppressed: bool) -> Vec<InputAction> {
        let mod_mask = self.active_mod_mask::<M>();
        let any_other = self.has_non_modifier_key::<M>();
        self.tick_hover(now, suppressed, mod_mask, any_other)
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn sync_pressed_codes(&mut self, codes: &HashSet<u32>) {
        self.down_codes = codes.clone();
        if self.down_codes.is_empty() {
            self.modifier_chord = false;
            let mut unused = Vec::new();
            self.reset_mod_trackers(false, &mut unused);
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux", test))]
    #[allow(clippy::too_many_arguments)]
    pub fn on_key<M: KeyMap>(
        &mut self,
        code: u32,
        is_down: bool,
        now: Instant,
        suppressed: bool,
        is_code_live: impl Fn(u32) -> bool,
        mods_override: Option<Vec<&'static str>>,
        dismiss_on_unmatched_key: bool,
    ) -> Vec<InputAction> {
        let mut out = Vec::new();
        let was_down = self.down_codes.contains(&code);
        if is_down {
            // Reconcile `down_codes` against OS key state on key-down events so a missed key-up
            // (e.g. UAC, lock screen, device reset) never permanently poisons modifier taps.
            self.down_codes.retain(|&k| k == code || is_code_live(k));
            self.down_codes.insert(code);
        } else {
            self.down_codes.remove(&code);
        }

        if suppressed {
            self.reset_mod_trackers(true, &mut out);
            self.active_hotkeys = self
                .parsed_hotkeys
                .iter()
                .filter(|hk| {
                    M::key_to_code(&hk.key).is_some_and(|target| self.down_codes.contains(&target))
                })
                .map(|hk| hk.action.clone())
                .collect();
            return out;
        }

        let mod_mask = mods_override
            .as_deref()
            .map(mods_to_mask)
            .unwrap_or_else(|| self.active_mod_mask::<M>());

        if M::is_escape(code) && is_down && !was_down {
            out.push(InputAction::Dismiss);
        }

        if M::is_space(code) {
            if is_down && !was_down && mod_mask == 0 {
                out.push(InputAction::OverlayPeek(true));
            } else if !is_down && was_down {
                out.push(InputAction::OverlayPeek(false));
            }
        }

        // Global multi-key hotkeys (edge-triggered, zero heap allocation on hot path)
        let mut matched_hotkey = false;
        for hk in &self.parsed_hotkeys {
            let pressed_now = hk.mod_mask == mod_mask
                && M::key_to_code(&hk.key)
                    .map(|target| self.down_codes.contains(&target))
                    .unwrap_or(false);
            if pressed_now {
                matched_hotkey = true;
                if !self.active_hotkeys.contains(&hk.action) {
                    self.active_hotkeys.insert(hk.action.clone());
                    let ok = self
                        .last_fire
                        .get(&hk.action)
                        .map(|t| now.duration_since(*t).as_millis() > 350)
                        .unwrap_or(true);
                    if ok {
                        self.last_fire.insert(hk.action.clone(), now);
                        out.push(InputAction::Hotkey(hk.action.clone()));
                    }
                }
            } else {
                self.active_hotkeys.remove(&hk.action);
            }
        }

        let any_other = self.has_non_modifier_key::<M>();
        if is_down && !M::is_modifier(code) {
            self.sel_mod_contaminated = true;
            self.hover_contaminated = true;
            if dismiss_on_unmatched_key
                && !was_down
                && !matched_hotkey
                && !M::is_escape(code)
                && !M::is_space(code)
            {
                out.push(InputAction::Dismiss);
            }
        }

        self.update_sel_mod_tracker(mod_mask, any_other, now, &mut out);
        self.update_hover_mod_tracker(mod_mask, any_other, now, &mut out);

        out
    }

    #[cfg(any(target_os = "macos", test))]
    #[allow(clippy::too_many_arguments)]
    pub fn on_poll_keys(
        &mut self,
        mods: &[&'static str],
        any_other_key: bool,
        esc_down: bool,
        space_down: bool,
        is_key_down: impl Fn(&str) -> bool,
        now: Instant,
        suppressed: bool,
    ) -> Vec<InputAction> {
        let mut out = Vec::new();
        if suppressed {
            self.poll_prev_esc = esc_down;
            self.poll_prev_space = space_down;
            self.reset_mod_trackers(true, &mut out);
            // Only keys held during recording/copy need a release. The very
            // next event may already be a different, legitimate shortcut.
            self.active_hotkeys.clear();
            for hk in &self.parsed_hotkeys {
                if is_key_down(&hk.key) {
                    self.active_hotkeys.insert(hk.action.clone());
                }
            }
            return out;
        }

        let mod_mask = mods_to_mask(mods);
        if esc_down && !self.poll_prev_esc {
            out.push(InputAction::Dismiss);
        }
        if space_down && !self.poll_prev_space && mod_mask == 0 {
            out.push(InputAction::OverlayPeek(true));
        } else if !space_down && self.poll_prev_space {
            out.push(InputAction::OverlayPeek(false));
        }
        self.poll_prev_esc = esc_down;
        self.poll_prev_space = space_down;

        for hk in &self.parsed_hotkeys {
            // A key-up rearms the shortcut immediately. A modifier change while
            // holding the main key must not turn key repeat into another action.
            if !is_key_down(&hk.key) {
                self.active_hotkeys.remove(&hk.action);
            } else if hk.mod_mask == mod_mask && self.active_hotkeys.insert(hk.action.clone()) {
                out.push(InputAction::Hotkey(hk.action.clone()));
            }
        }

        if any_other_key {
            self.sel_mod_contaminated = true;
            self.hover_contaminated = true;
        }

        self.update_sel_mod_tracker(mod_mask, any_other_key, now, &mut out);
        self.update_hover_mod_tracker(mod_mask, any_other_key, now, &mut out);
        out.extend(self.tick_hover(now, false, mod_mask, any_other_key));
        out
    }

    #[cfg(any(target_os = "windows", target_os = "macos", test))]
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

    #[cfg(any(target_os = "windows", target_os = "macos", test))]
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

    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    #[allow(clippy::too_many_arguments)]
    pub fn on_lbutton_up(
        &mut self,
        pos: (i32, i32),
        now: Instant,
        window_moved: bool,
        on_text_now: bool,
        ctrl_or_alt_held: bool,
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
        if was_down {
            let dist = (pos.0 - self.down_pos.0).abs() + (pos.1 - self.down_pos.1).abs();
            let click_gap =
                (pos.0 - self.last_click_pos.0).abs() + (pos.1 - self.last_click_pos.1).abs();
            let is_dbl =
                now.duration_since(self.last_click_up).as_millis() < 450 && click_gap <= 10;
            self.last_click_up = now;
            self.last_click_pos = pos;

            if !window_moved && !ctrl_or_alt_held && (dist >= 10 || is_dbl) {
                let span = [self.down_pos.0, self.down_pos.1, pos.0, pos.1];
                if self.snap.enable_mouse_selection {
                    let on_text = self.down_on_text || on_text_now;
                    self.last_selection_gesture = now;
                    out.push(InputAction::SelectionGesture {
                        is_multi_click: is_dbl && dist < 10,
                        started_on_text: on_text,
                        drag_span: Some(span),
                        evdev_delta: None,
                    });
                } else {
                    out.push(InputAction::SelectionSpan(span));
                }
            }
        }
        out
    }

    #[cfg(any(target_os = "windows", target_os = "macos", test))]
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

    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    pub fn on_rbutton_up(&mut self, recording: bool) -> Vec<InputAction> {
        let mut out = Vec::new();
        self.rbtn = false;
        if recording {
            self.reset_mod_trackers(true, &mut out);
        }
        out
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn on_relative_motion(&mut self, delta: i32, count_for_hover: bool, now: Instant) {
        let abs_d = delta.abs();
        if count_for_hover {
            self.last_mouse_move = now;
            self.hover_none_moved = self.hover_none_moved.saturating_add(abs_d);
            if self.hover_none_moved >= 5 {
                self.hover_none_armed = true;
            }
        }
        if self.lbtn {
            self.evdev_moved_px = self.evdev_moved_px.saturating_add(abs_d);
        } else {
            self.evdev_inter_click_moved = self.evdev_inter_click_moved.saturating_add(abs_d);
        }
    }

    /// A zoom gesture consumes this modifier hold, including the release tap.
    /// Leave unrelated shortcuts, overlays and the foreground app alone.
    pub fn on_ctrl_scroll(&mut self) -> Vec<InputAction> {
        self.modifier_chord = true;
        self.sel_mod_contaminated = true;
        self.hover_contaminated = true;
        self.hover_none_armed = false;
        if std::mem::take(&mut self.hover_triggered) {
            vec![InputAction::CancelHover]
        } else {
            Vec::new()
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux", test))]
    pub fn ctrl_held<M: KeyMap>(&self) -> bool {
        self.active_mod_mask::<M>() & MOD_CTRL != 0
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn on_scroll_wheel(&mut self, recording: bool) -> Vec<InputAction> {
        self.hover_none_armed = false;
        self.hover_none_moved = 0;
        if recording {
            Vec::new()
        } else {
            vec![InputAction::ScrollWheel]
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn on_evdev_lbutton_down(&mut self, now: Instant, recording: bool) -> Vec<InputAction> {
        let mut out = Vec::new();
        self.lbtn = true;
        self.evdev_moved_px = 0;
        self.evdev_down_at = now;
        self.hover_none_armed = false;
        self.hover_none_moved = 0;
        self.reset_mod_trackers(true, &mut out);
        if !recording {
            out.push(InputAction::OutsideClick);
        }
        out
    }

    #[cfg(target_os = "linux")]
    pub fn set_rbtn(&mut self, down: bool) {
        self.rbtn = down;
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn on_evdev_lbutton_up(&mut self, now: Instant, recording: bool) -> Vec<InputAction> {
        let mut out = Vec::new();
        if !self.lbtn {
            return out;
        }
        self.lbtn = false;
        if recording || !self.snap.enable_mouse_selection {
            return out;
        }
        if self.has_non_shift_mod::<evdev_keys::EvdevKeyMap>() {
            return out;
        }
        let elapsed = now.duration_since(self.evdev_down_at).as_secs_f32();
        let is_quick_click = self.evdev_moved_px < 10 && elapsed < 0.45;
        let within_dbl = now.duration_since(self.last_click_up).as_secs_f32() <= 0.48
            && self.evdev_inter_click_moved <= 36;
        if is_quick_click && within_dbl {
            self.evdev_click_count = self.evdev_click_count.saturating_add(1);
            self.last_click_up = now;
            self.evdev_inter_click_moved = 0;
            if self.evdev_click_count >= 2 {
                self.last_selection_gesture = now;
                out.push(InputAction::SelectionGesture {
                    is_multi_click: true,
                    started_on_text: false,
                    drag_span: None,
                    evdev_delta: None,
                });
            }
        } else if self.evdev_moved_px >= 10 && (0.02..=30.0).contains(&elapsed) {
            self.evdev_click_count = 0;
            self.evdev_inter_click_moved = 0;
            self.last_selection_gesture = now;
            out.push(InputAction::SelectionGesture {
                is_multi_click: false,
                started_on_text: false,
                drag_span: None,
                evdev_delta: None,
            });
        } else if is_quick_click {
            self.evdev_click_count = 1;
            self.last_click_up = now;
            self.evdev_inter_click_moved = 0;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::evdev_keys::{
        prune_stale_pressed_map, EvdevKeyMap, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_SPACE as EV_SPACE,
    };
    use super::win_keys::{WinKeyMap, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_SPACE};
    use super::*;

    fn default_cfg() -> ListenerConfig {
        let mut hotkeys = HashMap::new();
        hotkeys.insert("toggle_mini".into(), "Ctrl+Alt+N".into());
        hotkeys.insert("translate_selection".into(), "Ctrl".into());
        hotkeys.insert("ocr_translate".into(), "Ctrl+Shift+Z".into());
        ListenerConfig {
            enable_mouse_selection: true,
            enable_hover_lookup: true,
            hover_modifier: "ctrl".into(),
            selection_hold_ms: 0,
            hover_hold_ms: 0,
            hover_delay_ms: 200,
            hotkeys,
            enable_mouse_gestures: false,
            gesture_button: "right".into(),
            gesture_min_distance_px: 60,
            gesture_actions: crate::core::config::default_mouse_gestures(),
        }
    }

    #[test]
    fn releasing_a_chord_does_not_rearm_modifier_lookup() {
        let start = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), start);
        for (ms, mods) in [
            (0, &["ctrl", "shift"][..]),
            (50, &["ctrl"][..]),
            (400, &["ctrl"][..]),
            (500, &[][..]),
        ] {
            assert!(sm.on_poll_keys(mods, false, false, false, |_| false,
                start + Duration::from_millis(ms), false).is_empty());
        }
    }

    #[test]
    fn modifier_thresholds_separate_short_taps_selection_and_hover() {
        for ms in [80, 300, 700, 800] {
            let t = Instant::now();
            let mut cfg = default_cfg();
            cfg.selection_hold_ms = 250;
            cfg.hover_hold_ms = 750;
            let mut sm = InputStateMachine::new(cfg, t);
            sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t, false, |_| true, None, false);
            let now = t + Duration::from_millis(ms);
            let timer = sm.on_timer::<WinKeyMap>(now, false);
            assert_eq!(matches!(timer.as_slice(), [InputAction::HoverTrigger]), ms == 800);
            let release = sm.on_key::<WinKeyMap>(VK_LCONTROL, false, now, false, |_| false, None, false);
            assert_eq!(matches!(release.as_slice(), [InputAction::SelectionHotkeyTap]), matches!(ms, 300 | 700));
        }
    }

    #[test]
    fn short_ctrl_tap_triggers_selection_hotkey() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        let a1 = sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t0, false, |_| true, None, false);
        assert!(a1.is_empty());
        assert!(sm.needs_timer());

        let a2 = sm.on_key::<WinKeyMap>(
            VK_LCONTROL,
            false,
            t0 + Duration::from_millis(120),
            false,
            |_| false,
            None,
            false,
        );
        assert!(matches!(a2.as_slice(), [InputAction::SelectionHotkeyTap]));
    }

    #[test]
    fn ctrl_wheel_consumes_only_the_current_hold() {
        fn exercise<M: KeyMap>(ctrl: u32) {
            let start = Instant::now();
            let mut sm = InputStateMachine::new(default_cfg(), start);
            let key = |sm: &mut InputStateMachine, down, ms| {
                sm.on_key::<M>(ctrl, down, start + Duration::from_millis(ms),
                    false, |_| true, None, false)
            };
            assert!(!sm.ctrl_held::<M>());
            assert!(key(&mut sm, true, 0).is_empty());
            assert!(sm.ctrl_held::<M>());
            assert!(sm.on_ctrl_scroll().is_empty());
            assert!(key(&mut sm, true, 100).is_empty());
            assert!(!sm.needs_timer());
            assert!(sm.on_timer::<M>(start + Duration::from_secs(2), false).is_empty());
            assert!(key(&mut sm, false, 2100).is_empty());
            assert!(!sm.ctrl_held::<M>());
            assert!(key(&mut sm, true, 2200).is_empty());
            assert_eq!(sm.on_timer::<M>(start + Duration::from_secs(3), false),
                vec![InputAction::HoverTrigger]);
            assert_eq!(sm.on_ctrl_scroll(), vec![InputAction::CancelHover]);
            assert!(sm.on_ctrl_scroll().is_empty());
            assert!(key(&mut sm, false, 3100).is_empty());
            assert!(key(&mut sm, true, 3200).is_empty());
            assert_eq!(key(&mut sm, false, 3250), vec![InputAction::SelectionHotkeyTap]);
        }
        exercise::<WinKeyMap>(VK_LCONTROL);
        exercise::<WinKeyMap>(win_keys::VK_RCONTROL);
        exercise::<evdev_keys::EvdevKeyMap>(evdev_keys::KEY_LEFTCTRL);
        exercise::<evdev_keys::EvdevKeyMap>(evdev_keys::KEY_RIGHTCTRL);
    }

    #[test]
    fn evdev_disconnect_clears_zoom_without_breaking_the_next_ctrl_press() {
        let now = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), now);
        sm.on_key::<EvdevKeyMap>(KEY_LEFTCTRL, true, now, false, |_| true, None, true);
        sm.on_ctrl_scroll();
        sm.sync_pressed_codes(&HashSet::new());
        sm.on_key::<EvdevKeyMap>(KEY_LEFTCTRL, true, now, false, |_| true, None, true);
        assert_eq!(sm.on_timer::<EvdevKeyMap>(now + Duration::from_secs(1), false),
            vec![InputAction::HoverTrigger]);
    }

    #[test]
    fn mac_scroll_before_first_ctrl_sample_blocks_hold_and_tap() {
        let now = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), now);
        sm.on_ctrl_scroll();
        for (ms, mods) in [(0, &["ctrl"][..]), (1000, &["ctrl"][..]), (1050, &[][..])] {
            assert!(sm.on_poll_keys(mods, false, false, false, |_| false,
                now + Duration::from_millis(ms), false).is_empty());
        }
    }

    #[test]
    fn ctrl_c_combo_contaminates_and_blocks_selection_tap_and_hover() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);
        let vk_c = WinKeyMap::key_to_code("c").unwrap();

        sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t0, false, |_| true, None, false);
        sm.on_key::<WinKeyMap>(
            vk_c,
            true,
            t0 + Duration::from_millis(40),
            false,
            |_| true,
            None,
            false,
        );
        sm.on_key::<WinKeyMap>(
            vk_c,
            false,
            t0 + Duration::from_millis(80),
            false,
            |k| k == VK_LCONTROL,
            None,
            false,
        );

        let t_acts = sm.on_timer::<WinKeyMap>(t0 + Duration::from_millis(500), false);
        assert!(t_acts.is_empty());

        let up_acts = sm.on_key::<WinKeyMap>(
            VK_LCONTROL,
            false,
            t0 + Duration::from_millis(520),
            false,
            |_| false,
            None,
            false,
        );
        assert!(up_acts.is_empty());
    }

    #[test]
    fn stale_vk_pruned_after_missed_keyup_prevents_permanent_lockup() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);
        let vk_a = WinKeyMap::key_to_code("a").unwrap();

        sm.on_key::<WinKeyMap>(vk_a, true, t0, false, |_| true, None, false);
        assert!(sm.down_codes.contains(&vk_a));

        sm.on_key::<WinKeyMap>(
            VK_LCONTROL,
            true,
            t0 + Duration::from_secs(1),
            false,
            |k| k == VK_LCONTROL,
            None,
            false,
        );
        assert!(!sm.down_codes.contains(&vk_a));

        let acts = sm.on_key::<WinKeyMap>(
            VK_LCONTROL,
            false,
            t0 + Duration::from_millis(1100),
            false,
            |_| false,
            None,
            false,
        );
        assert!(matches!(acts.as_slice(), [InputAction::SelectionHotkeyTap]));
    }

    #[test]
    fn long_ctrl_hold_triggers_hover_and_suppresses_selection_tap_on_release() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t0, false, |_| true, None, false);
        assert!(sm
            .on_timer::<WinKeyMap>(t0 + Duration::from_millis(150), false)
            .is_empty());

        let fire = sm.on_timer::<WinKeyMap>(t0 + Duration::from_millis(300), false);
        assert!(matches!(fire.as_slice(), [InputAction::HoverTrigger]));
        assert!(!sm.needs_timer());

        let rel = sm.on_key::<WinKeyMap>(
            VK_LCONTROL,
            false,
            t0 + Duration::from_millis(400),
            false,
            |_| false,
            None,
            false,
        );
        assert!(matches!(rel.as_slice(), [InputAction::HoverRelease]));
    }

    #[test]
    fn recent_selection_gesture_extends_hover_hold_threshold_avoiding_race() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        let down = sm.on_lbutton_down((100, 100), true, false);
        assert!(matches!(down.as_slice(), [InputAction::OutsideClick]));
        let up = sm.on_lbutton_up(
            (180, 100),
            t0 + Duration::from_millis(80),
            false,
            true,
            false,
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

        let t_ctrl = t0 + Duration::from_millis(300);
        sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t_ctrl, false, |_| true, None, false);

        assert!(sm
            .on_timer::<WinKeyMap>(t_ctrl + Duration::from_millis(400), false)
            .is_empty());

        let tap = sm.on_key::<WinKeyMap>(
            VK_LCONTROL,
            false,
            t_ctrl + Duration::from_millis(450),
            false,
            |_| false,
            None,
            false,
        );
        assert!(matches!(tap.as_slice(), [InputAction::SelectionHotkeyTap]));

        let t_ctrl2 = t_ctrl + Duration::from_millis(500);
        sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t_ctrl2, false, |_| true, None, false);
        let hover = sm.on_timer::<WinKeyMap>(t_ctrl2 + Duration::from_millis(700), false);
        assert!(matches!(hover.as_slice(), [InputAction::HoverTrigger]));
    }

    #[test]
    fn hover_none_mode_arms_on_move_and_triggers_after_delay() {
        let t0 = Instant::now();
        let mut cfg = default_cfg();
        cfg.hover_modifier = "none".into();
        cfg.hover_delay_ms = 300;
        let mut sm = InputStateMachine::new(cfg, t0);

        assert!(sm.on_mouse_move((50, 50), t0 + Duration::from_millis(10), || false));
        assert!(sm.needs_timer());

        assert!(sm
            .on_timer::<WinKeyMap>(t0 + Duration::from_millis(200), false)
            .is_empty());
        let acts = sm.on_timer::<WinKeyMap>(t0 + Duration::from_millis(350), false);
        assert!(matches!(acts.as_slice(), [InputAction::HoverTrigger]));
        assert!(!sm.needs_timer());

        assert!(sm
            .on_timer::<WinKeyMap>(t0 + Duration::from_millis(1000), false)
            .is_empty());

        assert!(sm.on_mouse_move((60, 50), t0 + Duration::from_millis(1100), || false));
        assert!(sm.needs_timer());
        let acts2 = sm.on_timer::<WinKeyMap>(t0 + Duration::from_millis(1500), false);
        assert!(matches!(acts2.as_slice(), [InputAction::HoverTrigger]));
    }

    #[test]
    fn drag_window_move_does_not_emit_selection_gesture_but_double_click_does() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        sm.on_lbutton_down((200, 200), false, false);
        let moved = sm.on_lbutton_up(
            (300, 200),
            t0 + Duration::from_millis(100),
            true,
            false,
            false,
            false,
        );
        assert!(moved.is_empty());

        sm.on_lbutton_down((400, 400), true, false);
        let c1 = sm.on_lbutton_up(
            (400, 400),
            t0 + Duration::from_millis(600),
            false,
            true,
            false,
            false,
        );
        assert!(c1.is_empty());

        sm.on_lbutton_down((402, 401), true, false);
        let c2 = sm.on_lbutton_up(
            (402, 401),
            t0 + Duration::from_millis(750),
            false,
            true,
            false,
            false,
        );
        assert!(matches!(
            c2.as_slice(),
            [InputAction::SelectionGesture {
                is_multi_click: true,
                started_on_text: true,
                ..
            }]
        ));
    }

    #[test]
    fn multi_key_hotkey_is_edge_triggered_and_debounced() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);
        let vk_n = WinKeyMap::key_to_code("n").unwrap();

        sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t0, false, |_| true, None, false);
        sm.on_key::<WinKeyMap>(
            VK_LMENU,
            true,
            t0 + Duration::from_millis(10),
            false,
            |_| true,
            None,
            false,
        );
        let a1 = sm.on_key::<WinKeyMap>(
            vk_n,
            true,
            t0 + Duration::from_millis(20),
            false,
            |_| true,
            None,
            false,
        );
        assert!(matches!(a1.as_slice(), [InputAction::Hotkey(h)] if h == "toggle_mini"));

        let rep = sm.on_key::<WinKeyMap>(
            vk_n,
            true,
            t0 + Duration::from_millis(50),
            false,
            |_| true,
            None,
            false,
        );
        assert!(rep.is_empty());

        sm.on_key::<WinKeyMap>(
            vk_n,
            false,
            t0 + Duration::from_millis(80),
            false,
            |k| k != vk_n,
            None,
            false,
        );
        let debounced = sm.on_key::<WinKeyMap>(
            vk_n,
            true,
            t0 + Duration::from_millis(150),
            false,
            |_| true,
            None,
            false,
        );
        assert!(debounced.is_empty());

        sm.on_key::<WinKeyMap>(
            vk_n,
            false,
            t0 + Duration::from_millis(200),
            false,
            |k| k != vk_n,
            None,
            false,
        );
        let refired = sm.on_key::<WinKeyMap>(
            vk_n,
            true,
            t0 + Duration::from_millis(500),
            false,
            |_| true,
            None,
            false,
        );
        assert!(matches!(refired.as_slice(), [InputAction::Hotkey(h)] if h == "toggle_mini"));
    }

    #[test]
    fn space_peeks_overlay_and_escape_dismisses() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        let p = sm.on_key::<WinKeyMap>(VK_SPACE, true, t0, false, |_| true, None, false);
        assert!(matches!(p.as_slice(), [InputAction::OverlayPeek(true)]));
        let r = sm.on_key::<WinKeyMap>(
            VK_SPACE,
            false,
            t0 + Duration::from_millis(100),
            false,
            |_| false,
            None,
            false,
        );
        assert!(matches!(r.as_slice(), [InputAction::OverlayPeek(false)]));

        let d = sm.on_key::<WinKeyMap>(
            VK_ESCAPE,
            true,
            t0 + Duration::from_millis(200),
            false,
            |_| true,
            None,
            false,
        );
        assert!(matches!(d.as_slice(), [InputAction::Dismiss]));
    }

    #[test]
    fn suppressed_mode_blocks_emissions_and_resets_trackers() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t0, false, |_| true, None, false);
        let fire = sm.on_timer::<WinKeyMap>(t0 + Duration::from_millis(300), false);
        assert!(matches!(fire.as_slice(), [InputAction::HoverTrigger]));

        let sup = sm.on_timer::<WinKeyMap>(t0 + Duration::from_millis(350), true);
        assert!(matches!(sup.as_slice(), [InputAction::HoverRelease]));

        let vk_z = WinKeyMap::key_to_code("z").unwrap();
        sm.on_key::<WinKeyMap>(
            VK_LSHIFT,
            true,
            t0 + Duration::from_millis(360),
            true,
            |_| true,
            None,
            false,
        );
        let blocked = sm.on_key::<WinKeyMap>(
            vk_z,
            true,
            t0 + Duration::from_millis(370),
            true,
            |_| true,
            None,
            false,
        );
        assert!(blocked.is_empty());
    }

    #[test]
    fn right_click_dismisses_and_config_update_applies() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        let rd = sm.on_rbutton_down((10, 10), false);
        assert!(matches!(rd.as_slice(), [InputAction::OutsideClick]));
        let ru = sm.on_rbutton_up(false);
        assert!(ru.is_empty());

        let mut cfg2 = default_cfg();
        cfg2.enable_hover_lookup = false;
        sm.update_config(cfg2);
        sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t0, false, |_| true, None, false);
        assert!(sm
            .on_timer::<WinKeyMap>(t0 + Duration::from_millis(400), false)
            .is_empty());
    }

    #[test]
    fn linux_evdev_drag_then_ctrl_race_and_stale_key_pruning() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        // Drag gesture via evdev relative motion
        let down = sm.on_evdev_lbutton_down(t0, false);
        assert!(matches!(down.as_slice(), [InputAction::OutsideClick]));
        sm.on_relative_motion(12, true, t0 + Duration::from_millis(40));
        let up = sm.on_evdev_lbutton_up(t0 + Duration::from_millis(90), false);
        assert!(matches!(
            up.as_slice(),
            [InputAction::SelectionGesture {
                is_multi_click: false,
                ..
            }]
        ));

        // Immediately tap Ctrl within 1500ms: hover threshold is extended to 650ms
        let t_ctrl = t0 + Duration::from_millis(250);
        sm.on_key::<EvdevKeyMap>(KEY_LEFTCTRL, true, t_ctrl, false, |_| true, None, true);
        assert!(sm
            .on_timer::<EvdevKeyMap>(t_ctrl + Duration::from_millis(400), false)
            .is_empty());
        let tap = sm.on_key::<EvdevKeyMap>(
            KEY_LEFTCTRL,
            false,
            t_ctrl + Duration::from_millis(430),
            false,
            |_| false,
            None,
            true,
        );
        assert!(matches!(tap.as_slice(), [InputAction::SelectionHotkeyTap]));

        // Unmatched non-modifier key dismisses on Linux; Space peeks overlay
        let k_a = EvdevKeyMap::key_to_code("a").unwrap();
        let dis = sm.on_key::<EvdevKeyMap>(
            k_a,
            true,
            t_ctrl + Duration::from_millis(500),
            false,
            |_| true,
            None,
            true,
        );
        assert!(matches!(dis.as_slice(), [InputAction::Dismiss]));
        let pk = sm.on_key::<EvdevKeyMap>(
            EV_SPACE,
            true,
            t_ctrl + Duration::from_millis(550),
            false,
            |k| k == EV_SPACE,
            None,
            true,
        );
        assert!(matches!(pk.as_slice(), [InputAction::OverlayPeek(true)]));

        // Scroll wheel emits ScrollWheel
        assert!(matches!(
            sm.on_scroll_wheel(false).as_slice(),
            [InputAction::ScrollWheel]
        ));

        // Syncing empty pressed codes (after device disconnect/prune) clears stuck keys
        sm.sync_pressed_codes(&HashSet::new());
        assert!(sm.down_codes.is_empty());

        // Evdev stale key map pruning: non-modifier expires at 15s, modifier at 60s
        let mut dev_pressed: HashMap<u16, Instant> = HashMap::new();
        dev_pressed.insert(k_a as u16, t0);
        dev_pressed.insert(KEY_LEFTSHIFT as u16, t0);
        assert!(!prune_stale_pressed_map(
            &mut dev_pressed,
            t0 + Duration::from_secs(10)
        ));
        assert!(prune_stale_pressed_map(
            &mut dev_pressed,
            t0 + Duration::from_secs(20)
        ));
        assert!(!dev_pressed.contains_key(&(k_a as u16)));
        assert!(dev_pressed.contains_key(&(KEY_LEFTSHIFT as u16)));
        assert!(prune_stale_pressed_map(
            &mut dev_pressed,
            t0 + Duration::from_secs(65)
        ));
        assert!(dev_pressed.is_empty());
    }

    #[test]
    fn macos_copy_does_not_disarm_the_next_screenshot() {
        let now = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), now);
        assert!(sm.on_poll_keys(&["super"], true, false, false, |key| key == "c",
            now, true).is_empty());
        let shot = sm.on_poll_keys(&["ctrl", "shift"], true, false, false, |key| key == "z",
            now + Duration::from_millis(5), false);
        assert_eq!(shot, vec![InputAction::Hotkey("ocr_translate".into())]);
    }

    #[test]
    fn macos_shortcuts_rearm_on_key_up_not_on_timer_or_modifier_change() {
        let start = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), start);
        let mut sample = |mods: &[&'static str], down: bool, ms| {
            sm.on_poll_keys(mods, down, false, false, |k| k == "z" && down,
                start + Duration::from_millis(ms), false)
        };
        let chord = &["ctrl", "shift"];
        let expected = vec![InputAction::Hotkey("ocr_translate".into())];
        assert_eq!(sample(chord, true, 0), expected);
        assert!(sample(&["ctrl"], true, 12).is_empty());
        assert!(sample(chord, true, 25).is_empty());
        assert!(sample(chord, false, 45).is_empty());
        assert_eq!(sample(chord, true, 80), expected);
    }

    #[test]
    fn macos_poll_snapshot_handles_tap_combo_and_hover_race() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        // Drag selection on macOS
        sm.on_lbutton_down((50, 50), false, false);
        let sel = sm.on_lbutton_up(
            (130, 50),
            t0 + Duration::from_millis(60),
            false,
            false,
            false,
            false,
        );
        assert!(matches!(
            sel.as_slice(),
            [InputAction::SelectionGesture { .. }]
        ));

        // Press Ctrl shortly after selection, hold 350ms (< 650ms extended threshold), release -> tap
        let t_ctrl = t0 + Duration::from_millis(200);
        assert!(sm
            .on_poll_keys(&["ctrl"], false, false, false, |_| false, t_ctrl, false)
            .is_empty());
        assert!(sm
            .on_poll_keys(
                &["ctrl"],
                false,
                false,
                false,
                |_| false,
                t_ctrl + Duration::from_millis(350),
                false
            )
            .is_empty());
        let tap = sm.on_poll_keys(
            &[],
            false,
            false,
            false,
            |_| false,
            t_ctrl + Duration::from_millis(380),
            false,
        );
        assert!(matches!(tap.as_slice(), [InputAction::SelectionHotkeyTap]));

        // Ctrl+C combo contaminates and never fires tap or hover
        let t_combo = t0 + Duration::from_secs(2);
        sm.on_poll_keys(&["ctrl"], false, false, false, |_| false, t_combo, false);
        sm.on_poll_keys(
            &["ctrl"],
            true,
            false,
            false,
            |k| k == "c",
            t_combo + Duration::from_millis(30),
            false,
        );
        assert!(sm
            .on_poll_keys(
                &["ctrl"],
                false,
                false,
                false,
                |_| false,
                t_combo + Duration::from_millis(400),
                false
            )
            .is_empty());
        assert!(sm
            .on_poll_keys(
                &[],
                false,
                false,
                false,
                |_| false,
                t_combo + Duration::from_millis(420),
                false
            )
            .is_empty());

        // Long Ctrl hold -> HoverTrigger -> release -> HoverRelease
        let t_hold = t0 + Duration::from_secs(4);
        sm.on_poll_keys(&["ctrl"], false, false, false, |_| false, t_hold, false);
        let hov = sm.on_poll_keys(
            &["ctrl"],
            false,
            false,
            false,
            |_| false,
            t_hold + Duration::from_millis(300),
            false,
        );
        assert!(matches!(hov.as_slice(), [InputAction::HoverTrigger]));
        let rel = sm.on_poll_keys(
            &[],
            false,
            false,
            false,
            |_| false,
            t_hold + Duration::from_millis(350),
            false,
        );
        assert!(matches!(rel.as_slice(), [InputAction::HoverRelease]));
    }

    #[test]
    fn evdev_far_apart_rapid_clicks_do_not_trigger_multi_click() {
        let t0 = Instant::now();
        let mut sm = InputStateMachine::new(default_cfg(), t0);

        // First click at control A
        let _ = sm.on_evdev_lbutton_down(t0, false);
        let up1 = sm.on_evdev_lbutton_up(t0 + Duration::from_millis(40), false);
        assert!(up1.is_empty());

        // Move mouse far away (e.g. 120 raw units) before second rapid click
        sm.on_relative_motion(120, true, t0 + Duration::from_millis(90));

        // Second click 150ms later at control B: must NOT fire SelectionGesture
        let _ = sm.on_evdev_lbutton_down(t0 + Duration::from_millis(150), false);
        let up2 = sm.on_evdev_lbutton_up(t0 + Duration::from_millis(190), false);
        assert!(
            up2.is_empty(),
            "rapid clicks on two distant controls must not trigger double-click selection: {up2:?}"
        );

        // Now double-click in place at control B -> MUST fire SelectionGesture
        sm.on_relative_motion(2, true, t0 + Duration::from_millis(210));
        let _ = sm.on_evdev_lbutton_down(t0 + Duration::from_millis(240), false);
        let up3 = sm.on_evdev_lbutton_up(t0 + Duration::from_millis(280), false);
        assert!(matches!(
            up3.as_slice(),
            [InputAction::SelectionGesture {
                is_multi_click: true,
                ..
            }]
        ));
    }

    #[test]
    fn toggle_hover_free_hotkey_and_configured_delay_ms() {
        let t0 = Instant::now();
        let mut cfg = default_cfg();
        cfg.hotkeys.insert("toggle_hover_free".into(), "Ctrl+Alt+H".into());
        cfg.hover_delay_ms = 180;
        let mut sm = InputStateMachine::new(cfg.clone(), t0);
        let vk_h = WinKeyMap::key_to_code("h").unwrap();

        sm.on_key::<WinKeyMap>(VK_LCONTROL, true, t0, false, |_| true, None, false);
        sm.on_key::<WinKeyMap>(
            VK_LMENU,
            true,
            t0 + Duration::from_millis(10),
            false,
            |_| true,
            None,
            false,
        );
        let fired = sm.on_key::<WinKeyMap>(
            vk_h,
            true,
            t0 + Duration::from_millis(20),
            false,
            |_| true,
            None,
            false,
        );
        assert_eq!(fired, vec![InputAction::Hotkey("toggle_hover_free".into())]);

        // Release hotkey and switch to modifier-free hover mode
        sm.on_key::<WinKeyMap>(vk_h, false, t0 + Duration::from_millis(40), false, |_| true, None, false);
        sm.on_key::<WinKeyMap>(VK_LMENU, false, t0 + Duration::from_millis(45), false, |_| true, None, false);
        sm.on_key::<WinKeyMap>(VK_LCONTROL, false, t0 + Duration::from_millis(50), false, |_| false, None, false);

        let mut free_cfg = cfg.clone();
        free_cfg.hover_modifier = "none".into();
        sm.update_config(free_cfg);
        assert!(!sm.needs_timer());

        // Move pointer onto a word: respects the configured 180ms hover_delay_ms
        assert!(sm.on_mouse_move((100, 100), t0 + Duration::from_millis(100), || false));
        assert!(sm.needs_timer());
        assert!(sm
            .on_timer::<WinKeyMap>(t0 + Duration::from_millis(240), false)
            .is_empty());
        assert_eq!(
            sm.on_timer::<WinKeyMap>(t0 + Duration::from_millis(290), false),
            vec![InputAction::HoverTrigger]
        );
        assert!(!sm.needs_timer());

        // Switching back to Ctrl modifier disarms modifier-free timer
        sm.update_config(cfg);
        assert!(!sm.needs_timer());
        assert!(sm.on_mouse_move((120, 120), t0 + Duration::from_millis(400), || false));
        assert!(!sm.needs_timer());
        assert!(sm
            .on_timer::<WinKeyMap>(t0 + Duration::from_millis(700), false)
            .is_empty());
    }

    #[test]
    fn mouse_gestures_disabled_by_default_and_recognize_strokes_when_enabled() {
        let t0 = Instant::now();
        let mut cfg = default_cfg();
        let mut sm = InputStateMachine::new(cfg.clone(), t0);

        // Disabled by default: button down is never intercepted
        assert!(!sm.on_gesture_button_down((100, 100), "right", false));

        // Enable right-button gestures
        cfg.enable_mouse_gestures = true;
        sm.update_config(cfg);

        // Short right click -> moved=false, no gesture action
        assert!(sm.on_gesture_button_down((100, 100), "right", false));
        let (moved, acts) = sm.on_gesture_button_up((104, 102), false);
        assert!(!moved);
        assert!(acts.is_empty());

        // Right drag -> translate_selection
        assert!(sm.on_gesture_button_down((100, 100), "right", false));
        sm.on_gesture_move((170, 105));
        let (moved, acts) = sm.on_gesture_button_up((175, 105), false);
        assert!(moved);
        assert_eq!(
            acts,
            vec![InputAction::MouseGesture {
                action: "translate_selection".into(),
                start_pos: Some((100, 100)),
            }]
        );

        // Down then Right -> ocr_silent
        assert!(sm.on_gesture_button_down((100, 100), "right", false));
        sm.on_gesture_move((105, 170));
        sm.on_gesture_move((175, 172));
        let (moved, acts) = sm.on_gesture_button_up((180, 172), false);
        assert!(moved);
        assert_eq!(
            acts,
            vec![InputAction::MouseGesture {
                action: "ocr_silent".into(),
                start_pos: Some((100, 100)),
            }]
        );

        // Evdev relative gesture path (Linux) -> toggle_hover_free on Up
        assert!(sm.on_evdev_gesture_button("right", true, false).is_empty());
        sm.on_evdev_gesture_motion(0, -100);
        assert_eq!(
            sm.on_evdev_gesture_button("right", false, false),
            vec![InputAction::MouseGesture {
                action: "toggle_hover_free".into(),
                start_pos: None,
            }]
        );
    }
}
