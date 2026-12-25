use std::ffi::{c_char, c_void, CStr, CString};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::platform::clipboard::{read_clipboard, write_clipboard};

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
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> i32;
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

fn ensure_ax_trusted() -> bool {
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

fn frontmost_pid() -> u32 {
    unsafe {
        if !AXIsProcessTrusted() {
            return 0;
        }
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return 0;
        }
        let attr = cf_string_new("AXFocusedApplication");
        let mut app_val: CFTypeRef = std::ptr::null();
        let err = if !attr.is_null() {
            let e = AXUIElementCopyAttributeValue(sys, attr, &mut app_val);
            CFRelease(attr);
            e
        } else {
            -1
        };
        CFRelease(sys);
        if err != K_AX_ERROR_SUCCESS || app_val.is_null() {
            return 0;
        }
        let mut pid: i32 = 0;
        let _ = AXUIElementGetPid(app_val, &mut pid);
        CFRelease(app_val);
        pid.max(0) as u32
    }
}

pub fn capture_target_ctx(cursor: Option<(i32, i32)>) -> TargetCtx {
    TargetCtx {
        hwnd: 0,
        pid: frontmost_pid(),
        cursor,
    }
}

pub fn read_passive_status(_ctx: Option<&TargetCtx>) -> PassiveSelection {
    if !ensure_ax_trusted() {
        return PassiveSelection::Unavailable;
    }
    unsafe {
        let sys = AXUIElementCreateSystemWide();
        if sys.is_null() {
            return PassiveSelection::Unavailable;
        }
        let focused_attr = cf_string_new("AXFocusedUIElement");
        let mut focused_elem: CFTypeRef = std::ptr::null();
        let err1 = if !focused_attr.is_null() {
            let e = AXUIElementCopyAttributeValue(sys, focused_attr, &mut focused_elem);
            CFRelease(focused_attr);
            e
        } else {
            -1
        };
        CFRelease(sys);

        if err1 != K_AX_ERROR_SUCCESS || focused_elem.is_null() {
            return PassiveSelection::Unavailable;
        }

        let sel_attr = cf_string_new("AXSelectedText");
        let mut sel_val: CFTypeRef = std::ptr::null();
        let err2 = if !sel_attr.is_null() {
            let e = AXUIElementCopyAttributeValue(focused_elem, sel_attr, &mut sel_val);
            CFRelease(sel_attr);
            e
        } else {
            -1
        };
        CFRelease(focused_elem);

        if err2 != K_AX_ERROR_SUCCESS || sel_val.is_null() {
            return PassiveSelection::Unavailable;
        }
        let out = cf_string_to_rust(sel_val);
        CFRelease(sel_val);
        match out {
            Some(s) => PassiveSelection::Selected(s),
            None => PassiveSelection::Empty,
        }
    }
}

pub fn copy_fallback(ctx: Option<&TargetCtx>) -> Option<String> {
    static COPY_FALLBACK_LOCK: Mutex<()> = Mutex::new(());
    let _copy_guard = COPY_FALLBACK_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    if let Some(c) = ctx {
        if c.pid != 0 {
            let mut matched = false;
            for _ in 0..6 {
                let cur = frontmost_pid();
                if cur == 0 || cur == c.pid {
                    matched = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if !matched {
                return None;
            }
        }
    }

    let prev = read_clipboard();
    crate::platform::hotkeys::suppress_synthetic_input(350);
    let _ = Command::new("osascript")
        .args([
            "-e",
            "tell application \"System Events\" to keystroke \"c\" using {command down}",
        ])
        .output();

    let mut copied_raw = String::new();
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(20));
        let now = read_clipboard();
        if !now.trim().is_empty() && now != prev {
            copied_raw = now;
            break;
        }
    }
    if copied_raw.is_empty() {
        return None;
    }
    if !prev.is_empty() && prev != copied_raw {
        let _ = write_clipboard(&prev);
    }
    let trimmed = copied_raw.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}
