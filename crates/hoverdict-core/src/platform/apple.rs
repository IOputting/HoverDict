use std::ffi::{c_char, CStr};

unsafe extern "C" {
    fn hd_front(identity: *mut *mut c_char) -> i32;
    fn hd_apps() -> *mut c_char;
    fn hd_copy(pid: i32) -> *mut c_char;
    fn hd_display(x: i32, y: i32, bounds: *mut i32) -> bool;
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
