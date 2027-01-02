use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use crate::platform::apple;

use super::{PassiveSelection, TargetCtx};

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type AXUIElementRef = *const c_void;
type CFAllocatorRef = *const c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_AX_ERROR_SUCCESS: i32 = 0;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    fn hd_selection(element: AXUIElementRef, text: *mut CFStringRef, bounds: *mut f64) -> i32;
    fn hd_selection_at(pid: i32, x: i32, y: i32, text: *mut CFStringRef, bounds: *mut f64) -> i32;
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringGetLength(the_string: CFStringRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    static kAXTrustedCheckOptionPrompt: CFStringRef;

    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout_in_seconds: f32) -> i32;
}

static PROMPTED_ONCE: AtomicBool = AtomicBool::new(false);

fn cf_string_new(s: &str) -> CFStringRef {
    let Ok(cstr) = CString::new(s) else {
        return std::ptr::null();
    };
    unsafe { CFStringCreateWithCString(std::ptr::null(), cstr.as_ptr(), K_CF_STRING_ENCODING_UTF8) }
}

unsafe fn cf_string_to_rust(cf: CFStringRef) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    let len = CFStringGetLength(cf);
    if len <= 0 {
        return None;
    }
    let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
    if max_size <= 1 || max_size > 1_000_000 {
        return None;
    }
    let mut buf = vec![0u8; max_size as usize];
    let ok = CFStringGetCString(
        cf,
        buf.as_mut_ptr() as *mut c_char,
        max_size,
        K_CF_STRING_ENCODING_UTF8,
    );
    if ok == 0 {
        return None;
    }
    CStr::from_ptr(buf.as_ptr() as *const c_char)
        .to_str()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn ax_granted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

pub fn ensure_ax_trusted() -> bool {
    unsafe {
        if AXIsProcessTrusted() {
            return true;
        }
        if !PROMPTED_ONCE.swap(true, Ordering::SeqCst) {
            let keys = [kAXTrustedCheckOptionPrompt as CFTypeRef];
            let vals = [kCFBooleanTrue];
            let dict = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            let trusted = if !dict.is_null() {
                let res = AXIsProcessTrustedWithOptions(dict);
                CFRelease(dict);
                res
            } else {
                false
            };
            return trusted;
        }
        false
    }
}

pub fn capture_target_ctx(cursor: Option<(i32, i32)>) -> TargetCtx {
    TargetCtx {
        hwnd: 0,
        pid: apple::pid(),
        cursor,
    }
}

unsafe fn focused_element(target_pid: u32) -> AXUIElementRef {
    let attr = cf_string_new("AXFocusedUIElement");
    if attr.is_null() {
        return std::ptr::null();
    }
    let mut element = std::ptr::null();
    // Query the verified target application first so a stale or menu-bar SystemWide
    // focus never blocks reading the actual frontmost app's focused control.
    if target_pid > 0 {
        let app = AXUIElementCreateApplication(target_pid as i32);
        if !app.is_null() {
            AXUIElementSetMessagingTimeout(app, 0.15);
            AXUIElementCopyAttributeValue(app, attr, &mut element);
            CFRelease(app);
        }
    }
    if element.is_null() {
        let sys = AXUIElementCreateSystemWide();
        if !sys.is_null() {
            AXUIElementSetMessagingTimeout(sys, 0.15);
            AXUIElementCopyAttributeValue(sys, attr, &mut element);
            CFRelease(sys);
        }
    }
    CFRelease(attr);
    element
}

fn ensure_ax_manual(pid: u32) {
    static ENABLED_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    {
        let guard = ENABLED_PIDS.lock().unwrap_or_else(|e| e.into_inner());
        if guard.contains(&pid) {
            return;
        }
    }
    if apple::enable_ax_manual(pid) {
        let mut guard = ENABLED_PIDS.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.contains(&pid) {
            if guard.len() >= 64 {
                guard.remove(0);
            }
            guard.push(pid);
        }
    }
}

pub fn read_snapshot(ctx: Option<&TargetCtx>) -> (PassiveSelection, Option<[i32; 4]>) {
    let target = ctx.map_or(0, |t| t.pid);
    if target == 0 || target == std::process::id() || apple::pid() != target {
        return (PassiveSelection::Empty, None);
    }
    if !ensure_ax_trusted() {
        return (PassiveSelection::Unavailable, None);
    }
    ensure_ax_manual(target);
    unsafe {
        let element = focused_element(target);
        let mut value = std::ptr::null();
        let mut bounds = [0.0; 4];
        let mut status = -1;
        if !element.is_null() {
            let mut pid = 0;
            if AXUIElementGetPid(element, &mut pid) != K_AX_ERROR_SUCCESS || pid as u32 != target {
                CFRelease(element);
                return (PassiveSelection::Empty, None);
            }
            status = hd_selection(element, &mut value, bounds.as_mut_ptr());
        }
        if status == -2 {
            if !value.is_null() {
                CFRelease(value);
            }
            if !element.is_null() {
                CFRelease(element);
            }
            return (PassiveSelection::Denied, None);
        }
        let mut from_hit_test = false;
        if status != 1 {
            if !value.is_null() {
                CFRelease(value);
                value = std::ptr::null();
            }
            bounds = [0.0; 4];
            if let Some((x, y)) = ctx.and_then(|t| t.cursor) {
                let hit_status =
                    hd_selection_at(target as i32, x, y, &mut value, bounds.as_mut_ptr());
                if hit_status == 1 || hit_status == -2 || (status == -1 && hit_status == 0) {
                    status = hit_status;
                    from_hit_test = hit_status == 1;
                }
            }
        }
        let text = if value.is_null() {
            None
        } else {
            let result = cf_string_to_rust(value);
            CFRelease(value);
            result
        };
        if !element.is_null() {
            if !from_hit_test {
                let current = focused_element(target);
                let same = !current.is_null() && CFEqual(current, element) != 0;
                if !current.is_null() {
                    CFRelease(current);
                }
                CFRelease(element);
                if !same || apple::pid() != target {
                    return (PassiveSelection::Empty, None);
                }
            } else {
                CFRelease(element);
                if apple::pid() != target {
                    return (PassiveSelection::Empty, None);
                }
            }
        } else if apple::pid() != target {
            return (PassiveSelection::Empty, None);
        }
        match (status, text) {
            (1, Some(s)) => (PassiveSelection::Selected(s), super::ax_rect(bounds)),
            (-2, _) => (PassiveSelection::Denied, None),
            (-1, _) => (PassiveSelection::Unavailable, None),
            _ => (PassiveSelection::Empty, None),
        }
    }
}

pub fn copy_fallback(ctx: Option<&TargetCtx>) -> Option<String> {
    static COPY_FALLBACK_LOCK: Mutex<()> = Mutex::new(());
    let _copy_guard = COPY_FALLBACK_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    let target = ctx?.pid;
    if target == 0 || target == std::process::id() || target != apple::pid() {
        return None;
    }
    crate::platform::hotkeys::suppress_synthetic_input(700);
    let result = crate::platform::apple::copy(target);
    if result.is_none() {
        crate::platform::send_notification("HoverDict", "无法安全复制选区，请检查辅助功能权限或手动复制");
    }
    result
}
