//! Cross-platform clipboard & selection reader/writer (Linux Wayland/X11, Windows, macOS).

#[cfg(not(target_os = "windows"))]
use std::io::Write;
#[cfg(not(target_os = "windows"))]
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
use super::is_wayland;

#[cfg(not(target_os = "windows"))]
fn run_read(cmd: &str, args: &[&str]) -> String {
    let Ok(mut child) = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(450);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return String::new();
                }
                let mut buf = Vec::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = std::io::Read::read_to_end(&mut out, &mut buf);
                }
                return String::from_utf8_lossy(&buf).trim().to_string();
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return String::new();
                }
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return String::new();
            }
        }
    }
}

pub fn read_primary_selection() -> String {
    #[cfg(target_os = "linux")]
    {
        if is_wayland() {
            let txt = run_read("wl-paste", &["--primary", "--no-newline"]);
            if !txt.is_empty() {
                return txt;
            }
        }
        let txt = run_read("xclip", &["-o", "-selection", "primary"]);
        if !txt.is_empty() {
            return txt;
        }
        run_read("xsel", &["-o", "-p"])
    }

    #[cfg(target_os = "macos")]
    {
        // Save previous clipboard, send Cmd+C via System Events, read new text, restore if unchanged.
        let prev = read_clipboard();
        let _ = Command::new("osascript")
            .args([
                "-e",
                "tell application \"System Events\" to keystroke \"c\" using {command down}",
            ])
            .output();
        std::thread::sleep(std::time::Duration::from_millis(65));
        let now = read_clipboard();
        if !now.is_empty() && now != prev {
            now
        } else {
            String::new()
        }
    }

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
        // Track Win32 clipboard sequence number so even re-selecting the exact same text
        // reliably triggers the popup, and poll briefly for slower apps (Chrome/Electron/Office).
        let seq_before = unsafe { GetClipboardSequenceNumber() };
        win_send_ctrl_c();
        let mut changed = false;
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(16));
            if unsafe { GetClipboardSequenceNumber() } != seq_before {
                changed = true;
                break;
            }
        }
        if changed {
            read_clipboard()
        } else {
            String::new()
        }
    }
}

pub fn read_clipboard() -> String {
    #[cfg(target_os = "linux")]
    {
        if is_wayland() {
            let txt = run_read("wl-paste", &["--no-newline"]);
            if !txt.is_empty() {
                return txt;
            }
        }
        let txt = run_read("xclip", &["-o", "-selection", "clipboard"]);
        if !txt.is_empty() {
            return txt;
        }
        run_read("xsel", &["-o", "-b"])
    }

    #[cfg(target_os = "macos")]
    {
        run_read("pbpaste", &[])
    }

    #[cfg(target_os = "windows")]
    {
        win_read_clipboard()
    }
}

pub fn read_selection_or_clipboard() -> String {
    let p = read_primary_selection();
    if !p.is_empty() {
        p
    } else {
        read_clipboard()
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
        win_write_clipboard(text)
    }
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
                out = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
                    .trim()
                    .to_string();
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        out
    }
}

#[cfg(target_os = "windows")]
fn win_write_clipboard(text: &str) -> bool {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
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
            SetClipboardData(CF_UNICODETEXT, hmem);
        }
        CloseClipboard();
        true
    }
}

#[cfg(target_os = "windows")]
fn win_send_ctrl_c() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL,
    };
    let make = |vk: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        make(VK_CONTROL, 0),
        make(0x43, 0), // 'C'
        make(0x43, KEYEVENTF_KEYUP),
        make(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}
