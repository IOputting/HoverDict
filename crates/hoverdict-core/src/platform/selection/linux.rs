use crate::platform::clipboard::run_read;
use crate::platform::{is_wayland, which};

use super::{PassiveSelection, TargetCtx};

pub fn capture_target_ctx(cursor: Option<(i32, i32)>) -> TargetCtx {
    TargetCtx::empty(cursor)
}

pub fn read_passive_status(_ctx: Option<&TargetCtx>) -> PassiveSelection {
    let mut probed = false;
    if is_wayland() && which("wl-paste") {
        probed = true;
        let txt = run_read(
            "wl-paste",
            &["--primary", "--no-newline", "--type", "text/plain;charset=utf-8"],
        );
        if !txt.is_empty() {
            return PassiveSelection::Selected(txt);
        }
        let txt = run_read("wl-paste", &["--primary", "--no-newline"]);
        if !txt.is_empty() {
            return PassiveSelection::Selected(txt);
        }
    }
    if (!is_wayland() || std::env::var_os("DISPLAY").is_some()) && which("xclip") {
        probed = true;
        let txt = run_read("xclip", &["-o", "-selection", "primary"]);
        if !txt.is_empty() {
            return PassiveSelection::Selected(txt);
        }
    }
    if (!is_wayland() || std::env::var_os("DISPLAY").is_some()) && which("xsel") {
        probed = true;
        let txt = run_read("xsel", &["-o", "-p"]);
        if !txt.is_empty() {
            return PassiveSelection::Selected(txt);
        }
    }
    if probed {
        PassiveSelection::Empty
    } else {
        PassiveSelection::Unavailable
    }
}
