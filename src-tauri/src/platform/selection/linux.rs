use crate::platform::clipboard::run_read;
use crate::platform::is_wayland;

use super::TargetCtx;

pub fn capture_target_ctx(cursor: Option<(i32, i32)>) -> TargetCtx {
    TargetCtx::empty(cursor)
}

pub fn read_passive(_ctx: Option<&TargetCtx>) -> Option<String> {
    if is_wayland() {
        let txt = run_read("wl-paste", &["--primary", "--no-newline"]);
        if !txt.is_empty() {
            return Some(txt);
        }
    }
    let txt = run_read("xclip", &["-o", "-selection", "primary"]);
    if !txt.is_empty() {
        return Some(txt);
    }
    let txt = run_read("xsel", &["-o", "-p"]);
    if txt.is_empty() {
        None
    } else {
        Some(txt)
    }
}
