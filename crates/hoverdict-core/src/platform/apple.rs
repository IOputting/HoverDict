use std::ffi::{c_char, CStr, CString};

unsafe extern "C" {
    fn hd_front(identity: *mut *mut c_char) -> i32;
    fn hd_apps() -> *mut c_char;
    fn hd_copy(pid: i32) -> *mut c_char;
    fn hd_display(x: i32, y: i32, bounds: *mut i32) -> bool;
    fn hd_write_clipboard(utf8: *const c_char) -> bool;
    fn hd_write_clipboard_png(bytes: *const u8, len: usize) -> bool;
    fn hd_enable_ax_manual(pid: i32) -> bool;
    fn hd_macos_set_accessory_policy();
}

fn owned(p: *mut c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe {
        let s = CStr::from_ptr(p).to_string_lossy().into_owned();
        libc::free(p.cast());
        Some(s)
    }
}

pub(crate) fn pid() -> u32 {
    unsafe { hd_front(std::ptr::null_mut()).max(0) as u32 }
}

pub(super) fn identity() -> Option<String> {
    let mut p = std::ptr::null_mut();
    unsafe { hd_front(&mut p) };
    owned(p).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty())
}

pub(super) fn apps() -> String {
    owned(unsafe { hd_apps() }).unwrap_or_default()
}

pub(super) fn copy(target: u32) -> Option<String> {
    owned(unsafe { hd_copy(target as i32) })
}

pub(super) fn display(x: i32, y: i32) -> Option<[i32; 4]> {
    let mut bounds = [0; 4];
    unsafe { hd_display(x, y, bounds.as_mut_ptr()) }.then_some(bounds)
}

pub(super) fn write_clipboard(text: &str) -> bool {
    let Ok(cstr) = CString::new(text) else {
        return false;
    };
    unsafe { hd_write_clipboard(cstr.as_ptr()) }
}

pub(super) fn write_clipboard_png(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    unsafe { hd_write_clipboard_png(bytes.as_ptr(), bytes.len()) }
}

pub(super) fn enable_ax_manual(pid: u32) -> bool {
    if pid > 0 {
        unsafe { hd_enable_ax_manual(pid as i32) }
    } else {
        false
    }
}

pub fn set_accessory_activation_policy() {
    unsafe { hd_macos_set_accessory_policy() };
}

pub const MACOS_BUNDLE_ID: &str = "io.github.hoverdict.macos";

#[derive(Debug, Clone)]
pub struct TccResetOutcome {
    pub service: &'static str,
    pub label: &'static str,
    pub ok: bool,
    pub detail: String,
}

/// Explicitly reset user-selected macOS TCC permission entries for `io.github.hoverdict.macos`.
/// Never skips an item based on preflight status (because ad-hoc signature updates can leave
/// preflight returning stale values). Captures stdout/stderr and reports per-item results.
pub fn reset_selected_permissions(
    reset_ax: bool,
    reset_capture: bool,
    reset_listen: bool,
) -> Vec<TccResetOutcome> {
    let mut results = Vec::new();
    let targets = [
        (reset_ax, "Accessibility", "辅助功能"),
        (reset_capture, "ScreenCapture", "屏幕录制"),
        (reset_listen, "ListenEvent", "输入监控"),
    ];
    for (should_reset, service, label) in targets {
        if !should_reset {
            continue;
        }
        match std::process::Command::new("/usr/bin/tccutil")
            .args(["reset", service, MACOS_BUNDLE_ID])
            .output()
        {
            Ok(out) if out.status.success() => {
                results.push(TccResetOutcome {
                    service,
                    label,
                    ok: true,
                    detail: "已重置，待重新授权".into(),
                });
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let msg = if !stderr.is_empty() {
                    stderr
                } else if !stdout.is_empty() {
                    stdout
                } else {
                    format!("退出码 {:?}", out.status.code())
                };
                results.push(TccResetOutcome {
                    service,
                    label,
                    ok: false,
                    detail: msg,
                });
            }
            Err(e) => {
                results.push(TccResetOutcome {
                    service,
                    label,
                    ok: false,
                    detail: format!("无法启动 tccutil：{e}"),
                });
            }
        }
    }
    results
}
