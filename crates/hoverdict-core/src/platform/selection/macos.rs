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
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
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
        pid: apple::pid(),
        cursor,
    }
}

pub fn read_passive_status(ctx: Option<&TargetCtx>) -> PassiveSelection {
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

        let mut pid = 0;
        let target = ctx.map_or(0, |t| t.pid);
        if target == 0 || AXUIElementGetPid(focused_elem, &mut pid) != K_AX_ERROR_SUCCESS
            || pid <= 0 || pid as u32 != target || apple::pid() != target
        {
            CFRelease(focused_elem);
            return PassiveSelection::Empty;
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
        let out = if CFGetTypeID(sel_val) == CFStringGetTypeID() {
            cf_string_to_rust(sel_val)
        } else {
            None
        };
        CFRelease(sel_val);
        if apple::pid() != target {
            return PassiveSelection::Empty;
        }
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

    let target = ctx?.pid;
    if target == 0 || target != frontmost_pid() {
        return None;
    }
    crate::platform::hotkeys::suppress_synthetic_input(450);
    let result = crate::platform::apple::copy(target);
    if result.is_none() {
        crate::platform::send_notification("HoverDict", "无法安全复制选区，请检查辅助功能权限或手动复制");
    }
    result
}
