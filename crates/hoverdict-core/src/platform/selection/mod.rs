//! Passive-first cross-platform text selection reader.
//!
//! 1. Never synthesizes keystrokes on drag/selection release.
//! 2. Tries native passive APIs first (Windows UI Automation, macOS Accessibility API,
//!    Linux PRIMARY selection).
//! 3. Only when the user explicitly clicks the 「译」 popup or triggers the translate-selection
//!    hotkey does it fall back to terminal-safe synthetic copy + clipboard restoration.

use crate::core::text::sanitize_extracted_text;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{ax_granted, ensure_ax_trusted};
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::prewarm;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HoverUiaResult {
    /// When the hovered UI element has a concise single-word label (e.g. a desktop icon
    /// named "convert", "Internet", or "Antigravity"), return it directly without OCR.
    pub direct_word: Option<String>,
    /// Candidate words extracted from the element's accessible Name (used to fuzzy-correct
    /// minor 1-2 char OCR errors on multi-word labels).
    pub context_words: Vec<String>,
}

#[cfg(any(target_os = "windows", test))]
fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FFF).contains(&cp)
        || (0x3040..=0x30FF).contains(&cp)
        || (0xAC00..=0xD7AF).contains(&cp)
}

/// Parse an accessibility element's Name into either a direct single-word hit or
/// a list of context candidate words for OCR correction.
#[cfg(any(target_os = "windows", test))]
fn parse_uia_hover_name(raw: &str) -> HoverUiaResult {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 120 {
        return HoverUiaResult::default();
    }

    if let Some(tech) = crate::core::text::preserve_tech_token(trimmed) {
        return HoverUiaResult {
            direct_word: Some(tech.clone()),
            context_words: vec![tech],
        };
    }

    let is_sep = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '/'
                    | '\\'
                    | '_'
                    | '-'
                    | ':'
                    | ';'
                    | ','
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '|'
                    | '—'
                    | '–'
                    | '·'
                    | '•'
                    | '"'
                    | '\''
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
                    | '!'
                    | '?'
                    | '，'
                    | '。'
                    | '、'
                    | '；'
                    | '：'
                    | '！'
                    | '？'
                    | '（'
                    | '）'
                    | '【'
                    | '】'
                    | '「'
                    | '」'
                    | '『'
                    | '』'
                    | '《'
                    | '》'
                    | '〈'
                    | '〉'
                    | '～'
                    | '．'
            )
    };

    let mut words: Vec<String> = Vec::new();
    for tok in trimmed.split_whitespace() {
        if let Some(tech) = crate::core::text::preserve_tech_token(tok) {
            if !words.iter().any(|w| w.eq_ignore_ascii_case(&tech)) {
                words.push(tech);
            }
        }
    }
    let mut raw_non_empty_segs = 0usize;
    for seg in trimmed.split(is_sep) {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        raw_non_empty_segs += 1;
        if s.chars().count() > 40 {
            continue;
        }
        let valid = s.chars().any(is_cjk_char)
            || s.chars().filter(|c| c.is_alphabetic()).count() >= 2;
        if valid && !words.iter().any(|w| w.eq_ignore_ascii_case(s)) {
            words.push(s.to_string());
        }
    }

    if words.is_empty() {
        return HoverUiaResult::default();
    }

    // Direct hit ONLY when the entire label is a single unmodified word (no separators,
    // dropped digits/extensions, or deduplicated repeated compound tokens like "foo_foo").
    let single_clean = raw_non_empty_segs == 1
        && words.len() == 1
        && !trimmed.chars().any(is_sep)
        && trimmed == words[0]
        && (!words[0].chars().any(is_cjk_char) || words[0].chars().count() <= 6);

    HoverUiaResult {
        direct_word: if single_clean {
            Some(words[0].clone())
        } else {
            None
        },
        context_words: words,
    }
}

/// Read the accessible label of the UI element under screen coordinates (x, y).
pub fn read_hover_uia(x: i32, y: i32) -> HoverUiaResult {
    #[cfg(target_os = "windows")]
    {
        windows::read_hover_uia(x, y)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (x, y);
        HoverUiaResult::default()
    }
}

/// Returns true when screen coordinates (x, y) are over the desktop wallpaper / desktop icon list.
pub fn is_desktop_point(x: i32, y: i32) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_desktop_point(x, y)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (x, y);
        false
    }
}

/// Returns true when screen coordinates (x, y) are over a known text-bearing surface
/// (browsers, editors, terminals, PDF viewers) while excluding Desktop/Explorer/Taskbar.
#[cfg(not(target_os = "linux"))]
pub fn is_likely_text_surface(x: i32, y: i32) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_likely_text_surface(x, y)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (x, y);
        // Text support is confirmed by a passive AX read, never a synthetic copy.
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassiveSelection {
    /// Native accessibility/PRIMARY API confirmed non-empty selected text.
    Selected(String),
    /// Native accessibility/PRIMARY API confirmed that nothing is currently selected.
    Empty,
    /// Target control/app does not expose selection via passive API.
    Unavailable,
    /// Protected/secure input (e.g. password field): must never trigger copy fallback.
    Denied,
}

#[derive(Clone, Debug)]
pub struct TargetCtx {
    #[allow(dead_code)]
    pub hwnd: isize,
    #[allow(dead_code)]
    pub pid: u32,
    #[allow(dead_code)]
    pub cursor: Option<(i32, i32)>,
}

impl TargetCtx {
    pub fn empty(cursor: Option<(i32, i32)>) -> Self {
        Self {
            hwnd: 0,
            pid: 0,
            cursor,
        }
    }
}

/// A process alone is insufficient: two windows may share it.
#[cfg(not(target_os = "macos"))]
pub fn foreground_id() -> Option<(isize, u32)> {
    #[cfg(target_os = "windows")]
    {
        let c = capture_target_ctx(None);
        (c.hwnd != 0 && c.pid != 0).then_some((c.hwnd, c.pid))
    }
    #[cfg(target_os = "linux")]
    {
        use std::process::Command;
        let (id, pid): (isize, u32) = if crate::platform::is_wayland() {
            if !crate::platform::which("hyprctl") {
                return None;
            }
            let out = Command::new("hyprctl").args(["activewindow", "-j"]).output().ok()?;
            if !out.status.success() {
                return None;
            }
            let obj: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
            (
                u64::from_str_radix(obj["address"].as_str()?.trim_start_matches("0x"), 16).ok()?
                    as isize,
                obj["pid"].as_u64()?.try_into().ok()?,
            )
        } else {
            if !crate::platform::which("xdotool") {
                return None;
            }
            let out = Command::new("xdotool").arg("getactivewindow").output().ok()?;
            if !out.status.success() {
                return None;
            }
            let id = std::str::from_utf8(&out.stdout).ok()?.trim();
            let res = Command::new("xdotool").args(["getwindowpid", id]).output().ok()?;
            if !res.status.success() {
                return None;
            }
            (
                id.parse().ok()?,
                std::str::from_utf8(&res.stdout).ok()?.trim().parse().ok()?,
            )
        };
        (id != 0 && pid != 0).then_some((id, pid))
    }
}

static LAST_EXTERNAL_FG: std::sync::Mutex<Option<(isize, u32, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// Remember the last verified external foreground window/process (never self or shell/tray),
/// so tray menu clicks (after Windows activates `Shell_TrayWnd`/`NotifyIconOverflowWindow`)
/// can still identify the user's source window reliably.
pub fn record_last_external_foreground(win: isize, pid: u32) {
    if !is_valid_external_target(win, pid) {
        return;
    }
    if let Ok(mut g) = LAST_EXTERNAL_FG.lock() {
        *g = Some((win, pid, std::time::Instant::now()));
    }
}

pub fn last_external_foreground(max_age: std::time::Duration) -> Option<(isize, u32)> {
    let (win, pid, at) = LAST_EXTERNAL_FG.lock().ok().and_then(|g| *g)?;
    if at.elapsed() > max_age {
        return None;
    }
    is_valid_external_target(win, pid).then_some((win, pid))
}

#[cfg(target_os = "macos")]
fn is_macos_shell_or_menubar_app() -> bool {
    let Some(id) = crate::platform::apple::identity() else {
        return false;
    };
    const SHELL_IDS: &[&str] = &[
        "com.apple.systemuiserver",
        "com.apple.controlcenter",
        "com.apple.notificationcenterui",
        "com.apple.dock",
        "com.apple.spotlight",
        "com.surteesstudios.bartender",
        "com.jordanbaird.ice",
        "com.dwarvesv.minimalbar",
        "com.mortennn.dozer",
        "com.bjango.istatmenus",
    ];
    SHELL_IDS.iter().any(|s| id.contains(s))
}

#[cfg(target_os = "linux")]
pub(crate) fn is_linux_shell_panel_name(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "gnome-shell"
            | "plasmashell"
            | "xfce4-panel"
            | "waybar"
            | "polybar"
            | "mate-panel"
            | "lxqt-panel"
            | "cinnamon"
            | "plank"
            | "latte-dock"
            | "kded5"
            | "kded6"
    )
}

#[cfg(target_os = "linux")]
fn is_linux_shell_or_panel_pid(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .is_some_and(|comm| is_linux_shell_panel_name(&comm))
}

pub fn is_shell_or_tray_point(x: i32, y: i32) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_shell_or_tray_point(x, y)
    }
    #[cfg(target_os = "macos")]
    {
        let in_menubar = crate::platform::apple::display(x, y)
            .is_some_and(|[_, my, _, _]| y >= my && y - my <= 44);
        in_menubar || is_macos_shell_or_menubar_app()
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (x, y);
        crate::platform::active_app_name().is_some_and(|app| is_linux_shell_panel_name(&app))
    }
}

/// Returns the current external foreground target `(win_id, pid)` if it is NOT HoverDict
/// itself and NOT an OS shell/desktop/taskbar/menu-bar surface.
pub fn external_foreground_id() -> Option<(isize, u32)> {
    let res = {
        #[cfg(target_os = "windows")]
        {
            let c = capture_target_ctx(None);
            if windows::is_self_or_shell_window(c.hwnd, c.pid) {
                None
            } else {
                Some((c.hwnd, c.pid))
            }
        }
        #[cfg(target_os = "macos")]
        {
            if is_macos_shell_or_menubar_app() {
                None
            } else {
                let pid = crate::platform::apple::pid();
                (pid != 0 && pid != std::process::id()).then_some((0, pid))
            }
        }
        #[cfg(target_os = "linux")]
        {
            foreground_id().filter(|&(_, pid)| {
                pid != 0 && pid != std::process::id() && !is_linux_shell_or_panel_pid(pid)
            })
        }
    };
    if let Some((win, pid)) = res {
        record_last_external_foreground(win, pid);
    }
    res
}

pub fn is_valid_external_target(win: isize, pid: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_valid_external_window(win, pid)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = win;
        pid != 0 && pid != std::process::id()
    }
    #[cfg(target_os = "linux")]
    {
        win != 0 && pid != 0 && pid != std::process::id() && !is_linux_shell_or_panel_pid(pid)
    }
}

#[cfg(target_os = "windows")]
pub fn restore_external_foreground(win: isize, pid: u32) -> bool {
    windows::restore_foreground_window(win, pid)
}

/// Check if the current system mouse cursor is an I-beam text selection cursor.
#[cfg(target_os = "windows")]
pub fn is_text_cursor() -> bool {
    windows::is_text_cursor()
}

/// Returns true when the foreground window is a known non-text system surface
/// (e.g. Windows Desktop, Taskbar, or system screen-clipping overlay).
#[cfg(not(target_os = "linux"))]
pub fn is_non_text_foreground() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_non_text_foreground()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Return the bounding rectangle `[x, y, w, h]` of the UI element containing the current selection
/// (used to compute full-width multi-line selection overlays without cutting off paragraphs).
#[cfg(not(target_os = "linux"))]
pub fn read_selection_container_rect(ctx: Option<&TargetCtx>) -> Option<[i32; 4]> {
    #[cfg(target_os = "windows")]
    {
        windows::read_selection_container_rect(ctx)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = ctx;
        None
    }
}

/// Snapshot the currently focused external window/process context before showing the 「译」 popup.
pub fn capture_target_ctx(cursor: Option<(i32, i32)>) -> TargetCtx {
    #[cfg(target_os = "windows")]
    {
        windows::capture_target_ctx(cursor)
    }
    #[cfg(target_os = "macos")]
    {
        macos::capture_target_ctx(cursor)
    }
    #[cfg(target_os = "linux")]
    {
        linux::capture_target_ctx(cursor)
    }
}

/// Passively read the currently selected text along with whether empty selection was confirmed.
pub fn read_passive_status(ctx: Option<&TargetCtx>) -> PassiveSelection {
    read_snapshot(ctx).0
}

#[cfg(any(target_os = "macos", test))]
fn ax_rect([x, y, w, h]: [f64; 4]) -> Option<[i32; 4]> {
    if ![x, y, w, h].iter().all(|n| n.is_finite() && n.abs() <= 1_000_000.0)
        || w <= 0.0 || h <= 0.0
    {
        return None;
    }
    Some([
        x.floor() as i32,
        y.floor() as i32,
        ((x + w).ceil() - x.floor()) as i32,
        ((y + h).ceil() - y.floor()) as i32,
    ])
}

/// Optional geometry is the selected range itself, not the containing window.
pub fn read_snapshot(ctx: Option<&TargetCtx>) -> (PassiveSelection, Option<[i32; 4]>) {
    #[cfg(target_os = "windows")]
    let (raw, rect) = (windows::read_passive_status(ctx), None);
    #[cfg(target_os = "linux")]
    let (raw, rect) = (linux::read_passive_status(ctx), None);
    #[cfg(target_os = "macos")]
    let (raw, rect) = macos::read_snapshot(ctx);
    match raw {
        PassiveSelection::Selected(s) => {
            let cleaned = sanitize_extracted_text(&s);
            if cleaned.is_empty() {
                (PassiveSelection::Empty, None)
            } else {
                (PassiveSelection::Selected(cleaned), rect)
            }
        }
        other => (other, None),
    }
}

/// Passively read the currently selected text without sending any synthetic keystrokes.
pub fn read_passive(ctx: Option<&TargetCtx>) -> Option<String> {
    match read_passive_status(ctx) {
        PassiveSelection::Selected(s) => Some(s),
        _ => None,
    }
}

/// Probe selected text via terminal-safe copy + clipboard restore when passive accessibility API
/// is unavailable for the target app. Returns `Some(text)` only if text was actually selected.
pub fn probe_copy_fallback(ctx: Option<&TargetCtx>) -> Option<String> {
    let raw: Option<String> = {
        #[cfg(target_os = "windows")]
        {
            windows::copy_fallback(ctx)
        }
        #[cfg(target_os = "macos")]
        {
            macos::copy_fallback(ctx)
        }
        #[cfg(target_os = "linux")]
        {
            let _ = ctx;
            None
        }
    };
    raw.map(|s| sanitize_extracted_text(&s))
        .filter(|s| !s.is_empty())
}

pub fn read_for_trigger(
    ctx: Option<&TargetCtx>,
    allow_copy: bool,
) -> (String, Option<[i32; 4]>) {
    let (status, rect) = read_snapshot(ctx);
    match status {
        PassiveSelection::Selected(txt) => (txt, rect),
        PassiveSelection::Denied => (String::new(), None),
        _ if allow_copy => (probe_copy_fallback(ctx).unwrap_or_default(), None),
        _ => (String::new(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ax_bounds_use_global_points_and_round_outward() {
        assert_eq!(ax_rect([-123.5, -10.5, 100.75, 19.5]), Some([-124, -11, 102, 20]));
        assert_eq!(ax_rect([0., 0., 0., 1.]), None);
        assert_eq!(ax_rect([0., 0., 1., f64::NAN]), None);
        assert_eq!(ax_rect([f64::INFINITY, 0., 1., 1.]), None);
    }

    #[test]
    fn parse_uia_hover_single_word_desktop_icons() {
        let r = parse_uia_hover_name("convert");
        assert_eq!(r.direct_word.as_deref(), Some("convert"));
        assert_eq!(r.context_words, vec!["convert"]);

        let r2 = parse_uia_hover_name("Antigravity");
        assert_eq!(r2.direct_word.as_deref(), Some("Antigravity"));

        let r3 = parse_uia_hover_name("回收站");
        assert_eq!(r3.direct_word.as_deref(), Some("回收站"));
    }

    #[test]
    fn parse_uia_hover_multi_word_returns_context_only() {
        let r = parse_uia_hover_name("Antigravity - Agentic Desktop Application");
        assert_eq!(r.direct_word, None);
        assert_eq!(
            r.context_words,
            vec!["Antigravity", "Agentic", "Desktop", "Application"]
        );

        let long_doc = "a ".repeat(80);
        assert_eq!(parse_uia_hover_name(&long_doc), HoverUiaResult::default());
    }

    #[test]
    fn parse_uia_hover_rejects_compound_deduped_and_preserves_tech_tokens() {
        // Repeated/compound labels must NOT direct-hit and skip OCR (H04).
        for compound in ["foo_foo", "File-2", "main.c", "1.Settings", "build(2)"] {
            let r = parse_uia_hover_name(compound);
            assert_eq!(
                r.direct_word, None,
                "compound label {compound:?} must not direct-hit"
            );
            assert!(!r.context_words.is_empty());
        }
        // Known tech tokens stay intact as direct_word instead of losing punctuation.
        for tech in [".NET", "C++", "C#", "F#", "g++"] {
            let r = parse_uia_hover_name(tech);
            assert_eq!(r.direct_word.as_deref(), Some(tech));
            assert_eq!(r.context_words, vec![tech]);
        }
    }
}
