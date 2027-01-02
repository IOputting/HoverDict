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
    const MAX_READ: usize = 256 * 1024;
    // Drain stdout concurrently on a background thread (capped at 256KB) so large
    // clipboard payloads (>64KB OS pipe buffer) never deadlock waiting for child exit.
    let reader_handle = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.take(MAX_READ as u64).read_to_end(&mut buf);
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
    let buf = reader_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    // If we hit MAX_READ and closed the pipe, the child may exit with SIGPIPE (`!ok`),
    // so still return the captured prefix.
    if !ok && buf.len() < MAX_READ {
        return String::new();
    }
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

pub fn write_clipboard(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }

    #[cfg(target_os = "linux")]
    {
        let candidates: Vec<(&str, &[&str])> = if is_wayland() {
            vec![
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["-b", "-i"]),
            ]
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
                let wrote = child
                    .stdin
                    .take()
                    .map(|mut stdin| stdin.write_all(text.as_bytes()).is_ok())
                    .unwrap_or(false);
                if !wrote {
                    let _ = child.kill();
                    let _ = child.wait();
                    continue;
                }
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_millis(600);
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
                if ok {
                    return true;
                }
            }
        }
        false
    }

    #[cfg(target_os = "macos")]
    {
        if crate::platform::apple::write_clipboard(text) {
            return true;
        }
        if let Ok(mut child) = Command::new("/usr/bin/pbcopy")
            .env("LC_ALL", "en_US.UTF-8")
            .env("LANG", "en_US.UTF-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if let Ok(status) = child.wait() {
                return status.success();
            }
        }
        false
    }

    #[cfg(target_os = "windows")]
    {
        win_write_clipboard(text, false)
    }
}

/// Snapshot of the Windows clipboard state before a synthetic copy fallback.
/// Skip synthetic copy if even one advertised format cannot be saved safely.
#[cfg(target_os = "windows")]
pub enum WinClipboardSnap {
    Empty,
    Text(String),
    Formats(Vec<(u32, Vec<u8>)>),
    Unavailable,
}

#[cfg(target_os = "windows")]
const MAX_CLIPBOARD_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

#[cfg(target_os = "windows")]
fn is_safe_registered_format(fmt: u32) -> bool {
    use windows_sys::Win32::System::DataExchange::GetClipboardFormatNameW;
    let mut buf = [0u16; 128];
    let len = unsafe { GetClipboardFormatNameW(fmt, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        name.as_str(),
        "HTML Format"
            | "Rich Text Format"
            | "Preferred DropEffect"
            | "PNG"
            | "GIF"
            | "JFIF"
            | "FileNameW"
            | "FileName"
    )
}

#[cfg(target_os = "windows")]
fn is_snapshotable_hglobal_format(fmt: u32, has_dibv5: bool) -> bool {
    const CF_TEXT: u32 = 1;
    const CF_OEMTEXT: u32 = 7;
    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const CF_LOCALE: u32 = 16;
    const CF_DIBV5: u32 = 17;
    match fmt {
        CF_TEXT | CF_OEMTEXT | CF_UNICODETEXT | CF_HDROP | CF_LOCALE | CF_DIBV5 => true,
        // Avoid double-storing CF_DIB + CF_DIBV5 (e.g. 33MB + 33MB for a 4K screenshot);
        // Windows automatically synthesizes CF_DIB and CF_BITMAP from CF_DIBV5.
        CF_DIB => !has_dibv5,
        0xC000..=0xFFFF => is_safe_registered_format(fmt),
        _ => false,
    }
}

#[cfg(target_os = "windows")]
fn open_clipboard_retry() -> bool {
    open_unchecked_retry()
}

#[cfg(target_os = "windows")]
fn open_unchecked_retry() -> bool {
    use windows_sys::Win32::System::DataExchange::OpenClipboard;
    unsafe {
        for _ in 0..15 {
            if OpenClipboard(WRITE_OWNER.with(|slot| slot.get())) != 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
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
thread_local! {
    static WRITE_OWNER: std::cell::Cell<windows_sys::Win32::Foundation::HWND> =
        const { std::cell::Cell::new(std::ptr::null_mut()) };
}

#[cfg(target_os = "windows")]
struct ClipboardWriter(windows_sys::Win32::Foundation::HWND);

#[cfg(target_os = "windows")]
impl ClipboardWriter {
    fn open() -> Option<Self> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
        use std::ptr::{null, null_mut};
        // Message-only built-in STATIC, owned by this thread. All data is rendered now.
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let hwnd = unsafe {
            CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0,
                HWND_MESSAGE, null_mut(), null_mut(), null())
        };
        if hwnd.is_null() { return None }
        WRITE_OWNER.with(|slot| slot.set(hwnd));
        let opened = open_clipboard_retry();
        WRITE_OWNER.with(|slot| slot.set(null_mut()));
        if !opened {
            unsafe { DestroyWindow(hwnd); }
            return None;
        }
        Some(Self(hwnd))
    }
}

#[cfg(target_os = "windows")]
impl Drop for ClipboardWriter {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::DataExchange::CloseClipboard();
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
        }
    }
}

#[cfg(target_os = "windows")]
struct Payload(u32, windows_sys::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
impl Payload {
    fn new(fmt: u32, bytes: &[u8]) -> Option<Self> {
        use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
        if fmt == 0 || bytes.is_empty() { return None }
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if h.is_null() { return None }
            let owned = Self(fmt, h);
            let ptr = GlobalLock(h).cast::<u8>();
            if ptr.is_null() { return None }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            GlobalUnlock(h);
            Some(owned)
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for Payload {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::GlobalFree(self.1); }
    }
}

#[cfg(target_os = "windows")]
fn publish(formats: &[(u32, Vec<u8>)], private: bool) -> bool {
    use windows_sys::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
    let mut items = Vec::new();
    for (fmt, bytes) in formats {
        let Some(item) = Payload::new(*fmt, bytes) else { return false };
        items.push(item);
    }
    if private && !items.is_empty() {
        for &fmt in history_exclusion_formats() {
            let Some(item) = Payload::new(fmt, &[0; 4]) else { return false };
            items.push(item);
        }
    }
    // Allocate and copy *all* payloads before the destructive operation.
    let Some(_guard) = ClipboardWriter::open() else { return false };
    if unsafe { EmptyClipboard() } == 0 { return false }
    let mut ok = true;
    for item in items {
        if unsafe { SetClipboardData(item.0, item.1) }.is_null() {
            ok = false;
        } else {
            std::mem::forget(item); // the OS now owns this handle
        }
    }
    ok
}

#[cfg(target_os = "windows")]
fn report_restore(ok: bool) -> bool {
    if !ok {
        crate::platform::send_notification("HoverDict", "无法完整恢复剪贴板，请检查当前内容");
    }
    ok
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
pub fn win_snapshot_clipboard() -> (WinClipboardSnap, u32) {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, CountClipboardFormats, EnumClipboardFormats, GetClipboardData,
        GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    if !open_clipboard_retry() {
        return (WinClipboardSnap::Unavailable, 0);
    }
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }
    let _close = Close;
    unsafe {
        let count = CountClipboardFormats();
        if count == 0 {
            return (WinClipboardSnap::Empty, GetClipboardSequenceNumber());
        }
        let has_dibv5 = IsClipboardFormatAvailable(17) != 0;
        let mut saved = Vec::new();
        let mut total = 0usize;
        let mut overflowed = false;
        let mut fmt = EnumClipboardFormats(0);
        while fmt != 0 {
            // The private writer recreates the exclusion flags.
            if !history_exclusion_formats().contains(&fmt)
                && is_snapshotable_hglobal_format(fmt, has_dibv5)
            {
                let h = GetClipboardData(fmt);
                if !h.is_null() {
                    let len = GlobalSize(h);
                    if len > 0 {
                        if total.saturating_add(len) > MAX_CLIPBOARD_SNAPSHOT_BYTES {
                            overflowed = true;
                            break;
                        }
                        let ptr = GlobalLock(h).cast::<u8>();
                        if !ptr.is_null() {
                            let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
                            GlobalUnlock(h);
                            total += len;
                            saved.push((fmt, bytes));
                        }
                    }
                }
            }
            fmt = EnumClipboardFormats(fmt);
        }
        let seq = GetClipboardSequenceNumber();
        if overflowed || saved.is_empty() {
            return (WinClipboardSnap::Unavailable, seq);
        }
        // Only the Unicode-only case is safe to re-encode as a single string.
        if saved.len() == 1 && saved[0].0 == 13 {
            let snap = match read_locked_unicodetext(GetClipboardData(13)) {
                Some(s) if s.is_empty() => WinClipboardSnap::Empty,
                Some(s) => WinClipboardSnap::Text(s),
                None => WinClipboardSnap::Unavailable,
            };
            return (snap, GetClipboardSequenceNumber());
        }
        (WinClipboardSnap::Formats(saved), seq)
    }
}

/// Atomically open the Windows clipboard, read `CF_UNICODETEXT` copied by the target app,
/// and restore `prev_snap` inside the same `OpenClipboard` lock.
/// Prevents `WM_RENDERFORMAT` delayed-rendering sequence bumps and multi-format `SetClipboardData`
/// races from discarding valid text or skipping clipboard restore.
#[cfg(target_os = "windows")]
pub fn win_read_and_restore_after_copy(
    seq_before: u32,
    prev_snap: WinClipboardSnap,
) -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, SetClipboardData,
    };
    const CF_UNICODETEXT: u32 = 13;

    // Pre-allocate restore payloads BEFORE opening the clipboard so restoration is atomic.
    let restore_formats: Option<Vec<(u32, Vec<u8>)>> = match prev_snap {
        WinClipboardSnap::Empty => Some(Vec::new()),
        WinClipboardSnap::Text(text) => {
            if text.contains('\0') {
                None
            } else {
                let bytes = text
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .flat_map(u16::to_le_bytes)
                    .collect();
                Some(vec![(CF_UNICODETEXT, bytes)])
            }
        }
        WinClipboardSnap::Formats(formats) => Some(formats),
        WinClipboardSnap::Unavailable => None,
    };

    let mut restore_items = Vec::new();
    let mut can_restore = false;
    if let Some(formats) = &restore_formats {
        let mut all_ok = true;
        for (fmt, bytes) in formats {
            match Payload::new(*fmt, bytes) {
                Some(item) => restore_items.push(item),
                None => {
                    all_ok = false;
                    break;
                }
            }
        }
        if all_ok && !restore_items.is_empty() {
            for &fmt in history_exclusion_formats() {
                match Payload::new(fmt, &[0; 4]) {
                    Some(item) => restore_items.push(item),
                    None => {
                        all_ok = false;
                        break;
                    }
                }
            }
        }
        can_restore = all_ok;
    }

    let _guard = ClipboardWriter::open()?;
    if unsafe { GetClipboardSequenceNumber() } == seq_before {
        return None;
    }
    let copied = unsafe { read_locked_unicodetext(GetClipboardData(CF_UNICODETEXT)) }
        .unwrap_or_default();

    if can_restore && unsafe { EmptyClipboard() } != 0 {
        for item in restore_items {
            if !unsafe { SetClipboardData(item.0, item.1) }.is_null() {
                std::mem::forget(item);
            }
        }
    }
    Some(copied)
}

/// Restore a previously snapshotted multi-format clipboard (including screenshots/files)
/// while excluding the restore from Windows Clipboard History (Win+V).
#[cfg(target_os = "windows")]
pub fn win_restore_clipboard_formats(formats: &[(u32, Vec<u8>)]) -> bool {
    report_restore(!formats.is_empty() && publish(formats, true))
}

#[cfg(target_os = "windows")]
pub fn win_clear_clipboard() -> bool {
    report_restore(publish(&[], false))
}

/// Write clipboard text on Windows while flagging it to be excluded from
/// Windows Clipboard History (Win+V) and cloud sync.
#[cfg(target_os = "windows")]
pub fn write_clipboard_private(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    report_restore(win_write_clipboard(text, true))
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
    if text.contains('\0') { return false }
    let bytes = text.encode_utf16().chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes).collect();
    publish(&[(13, bytes)], exclude_history)
}
