//! Cross-platform clipboard reader/writer (Linux Wayland/X11, Windows, macOS).

#[cfg(not(target_os = "windows"))]
use std::io::Write;
#[cfg(not(target_os = "windows"))]
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
use super::is_wayland;

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "windows")]
pub fn read_clipboard() -> String {
    win_read_clipboard()
}

/// Returns true when the Windows clipboard currently holds non-text data (such as an image,
/// copied files, or any non-Unicode format) that would be permanently lost if overwritten by
/// a synthetic copy fallback.
#[cfg(target_os = "windows")]
fn win_clipboard_has_non_text_content() -> bool {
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
/// Preserves empty clipboards, plain text, AND binary/multi-format payloads (such as
/// screenshots `CF_DIB`/`CF_DIBV5` and copied files `CF_HDROP` up to 24 MiB) so taking a
/// screenshot or copying a file never disables text selection fallback.
#[cfg(target_os = "windows")]
pub enum WinClipboardSnap {
    Empty,
    Text(String),
    Formats(Vec<(u32, Vec<u8>)>),
    Unavailable,
}

#[cfg(target_os = "windows")]
const MAX_CLIPBOARD_SNAPSHOT_BYTES: usize = 24 * 1024 * 1024;

#[cfg(target_os = "windows")]
fn is_snapshotable_hglobal_format(fmt: u32) -> bool {
    const CF_TEXT: u32 = 1;
    const CF_OEMTEXT: u32 = 7;
    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const CF_LOCALE: u32 = 16;
    const CF_DIBV5: u32 = 17;
    matches!(
        fmt,
        CF_TEXT | CF_OEMTEXT | CF_DIB | CF_UNICODETEXT | CF_HDROP | CF_LOCALE | CF_DIBV5
    ) || (0xC000..=0xFFFF).contains(&fmt)
}

#[cfg(target_os = "windows")]
fn open_clipboard_retry() -> bool {
    use windows_sys::Win32::System::DataExchange::OpenClipboard;
    unsafe {
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
    }
    false
}

#[cfg(target_os = "windows")]
fn history_exclusion_formats() -> &'static [u32; 3] {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    static FMTS: OnceLock<[u32; 3]> = OnceLock::new();
    FMTS.get_or_init(|| {
        [
            "ExcludeClipboardContentFromMonitorProcessing\0",
            "CanIncludeInClipboardHistory\0",
            "CanUploadToCloudClipboard\0",
        ]
        .map(|s| {
            let w: Vec<u16> = s.encode_utf16().collect();
            unsafe { RegisterClipboardFormatW(w.as_ptr()) }
        })
    })
}

#[cfg(target_os = "windows")]
unsafe fn write_history_exclusion_flags() {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::SetClipboardData;
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    for &fmt in history_exclusion_formats() {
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

#[cfg(target_os = "windows")]
unsafe fn read_locked_unicodetext(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> Option<String> {
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    if handle.is_null() {
        return None;
    }
    let max_u16 = GlobalSize(handle) / std::mem::size_of::<u16>();
    let ptr = GlobalLock(handle) as *const u16;
    if ptr.is_null() {
        return None;
    }
    let slice = std::slice::from_raw_parts(ptr, max_u16);
    let len = slice.iter().position(|&c| c == 0).unwrap_or(max_u16);
    let out = String::from_utf16_lossy(&slice[..len]);
    GlobalUnlock(handle);
    Some(out)
}

#[cfg(target_os = "windows")]
pub fn win_snapshot_clipboard() -> WinClipboardSnap {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, CountClipboardFormats, EnumClipboardFormats, GetClipboardData,
        IsClipboardFormatAvailable,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if !open_clipboard_retry() {
            return WinClipboardSnap::Unavailable;
        }
        if CountClipboardFormats() == 0 {
            CloseClipboard();
            return WinClipboardSnap::Empty;
        }

        // Fast path for plain text clipboards (no images / files / rich formats).
        if !win_clipboard_has_non_text_content() && IsClipboardFormatAvailable(CF_UNICODETEXT) != 0
        {
            let res = read_locked_unicodetext(GetClipboardData(CF_UNICODETEXT));
            CloseClipboard();
            return match res {
                Some(out) => WinClipboardSnap::Text(out),
                None => WinClipboardSnap::Unavailable,
            };
        }

        // Multi-format path: preserve screenshots (CF_DIB/CF_DIBV5), copied files (CF_HDROP),
        // HTML/RTF, etc. up to 24 MiB total.
        let skip_fmts = history_exclusion_formats();

        let mut saved: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut total_bytes = 0usize;
        let mut overflowed = false;
        let mut fmt = EnumClipboardFormats(0);
        while fmt != 0 {
            if is_snapshotable_hglobal_format(fmt) && !skip_fmts.contains(&fmt) {
                let handle = GetClipboardData(fmt);
                if !handle.is_null() {
                    let sz = GlobalSize(handle);
                    if sz > 0 {
                        if total_bytes.saturating_add(sz) > MAX_CLIPBOARD_SNAPSHOT_BYTES {
                            overflowed = true;
                            break;
                        }
                        let ptr = GlobalLock(handle) as *const u8;
                        if !ptr.is_null() {
                            let bytes = std::slice::from_raw_parts(ptr, sz).to_vec();
                            GlobalUnlock(handle);
                            total_bytes += sz;
                            saved.push((fmt, bytes));
                        }
                    }
                }
            }
            fmt = EnumClipboardFormats(fmt);
        }
        CloseClipboard();
        if overflowed || saved.is_empty() {
            WinClipboardSnap::Unavailable
        } else {
            WinClipboardSnap::Formats(saved)
        }
    }
}

/// Restore a previously snapshotted multi-format clipboard (including screenshots/files)
/// while excluding the restore from Windows Clipboard History (Win+V).
#[cfg(target_os = "windows")]
pub fn win_restore_clipboard_formats(formats: &[(u32, Vec<u8>)]) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    if formats.is_empty() {
        return false;
    }
    unsafe {
        if !open_clipboard_retry() {
            return false;
        }
        EmptyClipboard();
        for (fmt, bytes) in formats {
            if bytes.is_empty() {
                continue;
            }
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if hmem.is_null() {
                continue;
            }
            let ptr = GlobalLock(hmem) as *mut u8;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                GlobalUnlock(hmem);
                if SetClipboardData(*fmt, hmem).is_null() {
                    GlobalFree(hmem);
                }
            } else {
                GlobalFree(hmem);
            }
        }
        write_history_exclusion_flags();
        CloseClipboard();
        true
    }
}

#[cfg(target_os = "windows")]
pub fn win_clear_clipboard() -> bool {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard};
    unsafe {
        if !open_clipboard_retry() {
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
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if !open_clipboard_retry() {
            return String::new();
        }
        let out = read_locked_unicodetext(GetClipboardData(CF_UNICODETEXT)).unwrap_or_default();
        CloseClipboard();
        out
    }
}

#[cfg(target_os = "windows")]
fn win_write_clipboard(text: &str, exclude_history: bool) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        if !open_clipboard_retry() {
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
            write_history_exclusion_flags();
        }

        CloseClipboard();
        true
    }
}
