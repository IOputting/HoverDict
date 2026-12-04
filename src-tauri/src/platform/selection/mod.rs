//! Passive-first cross-platform text selection reader.
//!
//! 1. Never synthesizes keystrokes on drag/selection release.
//! 2. Tries native passive APIs first (Windows UI Automation, macOS Accessibility API,
//!    Linux PRIMARY selection).
//! 3. Only when the user explicitly clicks the 「译」 popup or triggers the translate-selection
//!    hotkey does it fall back to terminal-safe synthetic copy + clipboard restoration.

use std::time::Instant;

use crate::platform::clipboard::read_clipboard;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[derive(Clone, Debug)]
pub struct TargetCtx {
    #[allow(dead_code)]
    pub hwnd: isize,
    #[allow(dead_code)]
    pub pid: u32,
    #[allow(dead_code)]
    pub process_name: String,
    #[allow(dead_code)]
    pub cursor: Option<(i32, i32)>,
    pub captured_at: Instant,
}

impl TargetCtx {
    pub fn empty(cursor: Option<(i32, i32)>) -> Self {
        Self {
            hwnd: 0,
            pid: 0,
            process_name: String::new(),
            cursor,
            captured_at: Instant::now(),
        }
    }
}

/// Check if the current system mouse cursor is an I-beam text selection cursor.
#[allow(dead_code)]
pub fn is_text_cursor() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_text_cursor()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Returns true when the foreground window is a known non-text system surface
/// (e.g. Windows Desktop, Taskbar, or system screen-clipping overlay).
#[allow(dead_code)]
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

/// Passively read the currently selected text without sending any synthetic keystrokes.
pub fn read_passive(ctx: Option<&TargetCtx>) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        windows::read_passive(ctx)
    }
    #[cfg(target_os = "macos")]
    {
        macos::read_passive(ctx)
    }
    #[cfg(target_os = "linux")]
    {
        linux::read_passive(ctx)
    }
}

/// Read selected text when the user explicitly confirms (clicking 「译」 or pressing hotkey).
/// Tries passive native API first, then falls back to terminal-safe copy + clipboard restore.
pub fn read_with_copy_fallback(ctx: Option<&TargetCtx>) -> Option<String> {
    if let Some(txt) = read_passive(ctx) {
        if !txt.is_empty() {
            return Some(txt);
        }
    }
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
        None
    }
}

/// Used by the explicit "translate_selection" hotkey: passive read -> copy fallback -> clipboard.
pub fn read_selection_or_clipboard(ctx: Option<&TargetCtx>) -> String {
    if let Some(txt) = read_with_copy_fallback(ctx) {
        if !txt.is_empty() {
            return txt;
        }
    }
    read_clipboard()
}
