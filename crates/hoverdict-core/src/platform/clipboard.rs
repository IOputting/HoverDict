//! Cross-platform clipboard reader/writer (Linux Wayland/X11, Windows, macOS).

#[cfg(not(target_os = "windows"))]
use std::io::Write;
#[cfg(not(target_os = "windows"))]
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
use super::is_wayland;

#[cfg(not(target_os = "windows"))]
fn run_read_raw(cmd: &str, args: &[&str]) -> String {
    use std::io::Read;
    let Ok(mut child) = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    // Drain stdout concurrently on a background thread (capped at 256KB) so large
    // clipboard payloads (>64KB OS pipe buffer) never deadlock waiting for child exit.
    let reader_handle = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.take(256 * 1024).read_to_end(&mut buf);
            buf
        })
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(450);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    if !ok {
        return String::new();
    }
    let buf = reader_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(target_os = "linux")]
pub(crate) fn run_read(cmd: &str, args: &[&str]) -> String {
    run_read_raw(cmd, args).trim().to_string()
}

#[cfg(not(target_os = "linux"))]
pub fn read_clipboard() -> String {
    #[cfg(target_os = "macos")]
    {
        run_read_raw("pbpaste", &[])
    }

    #[cfg(target_os = "windows")]
    {
        win_read_clipboard()
    }
}

/// Returns true when the Windows clipboard currently holds non-text data (such as an image,
/// copied files, or any non-Unicode format) that would be permanently lost if overwritten by
/// a synthetic copy fallback.
#[cfg(target_os = "windows")]
pub fn win_clipboard_has_non_text_content() -> bool {
    use windows_sys::Win32::System::DataExchange::{
        CountClipboardFormats, IsClipboardFormatAvailable,
    };
    const CF_BITMAP: u32 = 2;
    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_ENHMETAFILE: u32 = 14;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;
    unsafe {
        if IsClipboardFormatAvailable(CF_BITMAP) != 0
            || IsClipboardFormatAvailable(CF_DIB) != 0
            || IsClipboardFormatAvailable(CF_DIBV5) != 0
            || IsClipboardFormatAvailable(CF_HDROP) != 0
            || IsClipboardFormatAvailable(CF_ENHMETAFILE) != 0
        {
            return true;
        }
        CountClipboardFormats() > 0 && IsClipboardFormatAvailable(CF_UNICODETEXT) == 0
    }
}

pub fn write_clipboard(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }

    #[cfg(target_os = "linux")]
    {
        let candidates: Vec<(&str, &[&str])> = if is_wayland() {
            vec![("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])]
        } else {
            vec![
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["-b", "-i"]),
            ]
        };
        for (bin, args) in candidates {
            if let Ok(mut child) = Command::new(bin)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                let _ = child.wait();
                return true;
            }
        }
        false
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(mut child) = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
            return true;
        }
        false
    }

    #[cfg(target_os = "windows")]
    {
        win_write_clipboard(text, false)
    }
}

/// Snapshot of the Windows clipboard state before a synthetic copy fallback.
/// Distinguishes an empty clipboard from a temporary open failure so empty clipboards
/// can be restored cleanly and locked clipboards are never clobbered.
#[cfg(target_os = "windows")]
pub enum WinClipboardSnap {
    Empty,
    Text(String),
    Unavailable,
}

#[cfg(target_os = "windows")]
pub fn win_snapshot_clipboard() -> WinClipboardSnap {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, CountClipboardFormats, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
            return WinClipboardSnap::Unavailable;
        }
        if CountClipboardFormats() == 0 {
            CloseClipboard();
            return WinClipboardSnap::Empty;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let mut out = String::new();
        if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                out = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        WinClipboardSnap::Text(out)
    }
}

#[cfg(target_os = "windows")]
pub fn win_clear_clipboard() -> bool {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard};
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
            return false;
        }
        let ok = EmptyClipboard() != 0;
        CloseClipboard();
        ok
    }
}

/// Write clipboard text on Windows while flagging it to be excluded from
/// Windows Clipboard History (Win+V) and cloud sync.
#[cfg(target_os = "windows")]
pub fn write_clipboard_private(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    win_write_clipboard(text, true)
}

#[cfg(target_os = "windows")]
fn win_read_clipboard() -> String {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
            return String::new();
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let mut out = String::new();
        if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                out = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        out
    }
}

#[cfg(target_os = "windows")]
fn win_write_clipboard(text: &str, exclude_history: bool) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(hmem) as *mut u16;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                GlobalFree(hmem);
            }
        } else {
            GlobalFree(hmem);
        }

        if exclude_history {
            for fmt_name in [
                "ExcludeClipboardContentFromMonitorProcessing\0",
                "CanIncludeInClipboardHistory\0",
                "CanUploadToCloudClipboard\0",
            ] {
                let name_w: Vec<u16> = fmt_name.encode_utf16().collect();
                let fmt = RegisterClipboardFormatW(name_w.as_ptr());
                if fmt != 0 {
                    let hflag = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<u32>());
                    if !hflag.is_null() {
                        let p = GlobalLock(hflag) as *mut u32;
                        if !p.is_null() {
                            *p = 0;
                            GlobalUnlock(hflag);
                            if SetClipboardData(fmt, hflag).is_null() {
                                GlobalFree(hflag);
                            }
                        } else {
                            GlobalFree(hflag);
                        }
                    }
                }
            }
        }

        CloseClipboard();
        true
    }
}
