use std::ffi::{c_char, CStr, CString};

unsafe extern "C" {
    fn hd_front(identity: *mut *mut c_char) -> i32;
    fn hd_apps() -> *mut c_char;
    fn hd_copy(pid: i32) -> *mut c_char;
    fn hd_display(x: i32, y: i32, bounds: *mut i32) -> bool;
    fn hd_write_clipboard(utf8: *const c_char) -> bool;
    fn hd_enable_ax_manual(pid: i32);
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

pub(super) fn enable_ax_manual(pid: u32) {
    if pid > 0 {
        unsafe { hd_enable_ax_manual(pid as i32) };
    }
}

pub fn set_accessory_activation_policy() {
    unsafe { hd_macos_set_accessory_policy() };
}

pub const MACOS_BUNDLE_ID: &str = "io.github.hoverdict.macos";

/// Reset stale macOS TCC permission entries for `io.github.hoverdict.macos`
/// when an ad-hoc signed update invalidates the old CDHash while System Settings
/// still shows the old checkbox as enabled. Only resets permissions that are
/// currently NOT granted.
pub fn reset_stale_tcc_permissions(
    reset_ax: bool,
    reset_capture: bool,
    reset_listen: bool,
) -> Vec<&'static str> {
    let mut cleared = Vec::new();
    let targets = [
        (reset_ax, "Accessibility"),
        (reset_capture, "ScreenCapture"),
        (reset_listen, "ListenEvent"),
    ];
    for (should_reset, service) in targets {
        if !should_reset {
            continue;
        }
        let ok = std::process::Command::new("/usr/bin/tccutil")
            .args(["reset", service, MACOS_BUNDLE_ID])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            cleared.push(service);
        }
    }
    cleared
}
