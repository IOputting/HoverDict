use std::path::Path;
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_TextPatternId,
};
use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VK_CONTROL, VK_INSERT, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::platform::clipboard::{read_clipboard, write_clipboard_private};

use super::TargetCtx;

const UIA_TIMEOUT: Duration = Duration::from_millis(150);

const KNOWN_TERMINALS: &[&str] = &[
    "windowsterminal.exe",
    "wt.exe",
    "conhost.exe",
    "openconsole.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "wezterm-gui.exe",
    "alacritty.exe",
    "mintty.exe",
    "kitty.exe",
    "tabby.exe",
    "hyper.exe",
    "putty.exe",
    "xshell.exe",
    "mobaxterm.exe",
];

fn is_terminal_process(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    KNOWN_TERMINALS.iter().any(|&t| t == lower)
}

fn process_name_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 || len == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
    }
}

pub fn capture_target_ctx(cursor: Option<(i32, i32)>) -> TargetCtx {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    let mut pid: u32 = 0;
    if !hwnd.is_null() {
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
    }
    TargetCtx {
        hwnd: hwnd as isize,
        pid,
        process_name: process_name_for_pid(pid),
        cursor,
        captured_at: Instant::now(),
    }
}

struct UiaRequest {
    cursor: Option<(i32, i32)>,
    reply: mpsc::SyncSender<Option<String>>,
}

static UIA_WORKER: OnceLock<mpsc::Sender<UiaRequest>> = OnceLock::new();

fn uia_worker() -> &'static mpsc::Sender<UiaRequest> {
    UIA_WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<UiaRequest>();
        let _ = std::thread::Builder::new()
            .name("hd-uia-worker".into())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                let uia: Option<IUIAutomation> =
                    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
                while let Ok(req) = rx.recv() {
                    let result = uia
                        .as_ref()
                        .and_then(|u| query_uia_selection(u, req.cursor));
                    let _ = req.reply.try_send(result);
                }
            });
        tx
    })
}

fn query_uia_selection(uia: &IUIAutomation, cursor: Option<(i32, i32)>) -> Option<String> {
    let focused = unsafe { uia.GetFocusedElement() }.ok();
    if let Some(ref elem) = focused {
        if let Some(txt) = extract_text_pattern(elem) {
            return Some(txt);
        }
    }
    if let Some((x, y)) = cursor {
        if let Ok(elem) = unsafe { uia.ElementFromPoint(POINT { x, y }) } {
            if let Some(txt) = extract_text_pattern(&elem) {
                return Some(txt);
            }
        }
    }
    None
}

fn extract_text_pattern(
    elem: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> Option<String> {
    let pat_unk = unsafe { elem.GetCurrentPattern(UIA_TextPatternId) }.ok()?;
    let pat: IUIAutomationTextPattern = pat_unk.cast().ok()?;
    let ranges = unsafe { pat.GetSelection() }.ok()?;
    let count = unsafe { ranges.Length() }.ok()?;
    if count <= 0 {
        return None;
    }
    let mut parts = Vec::new();
    for i in 0..count {
        if let Ok(range) = unsafe { ranges.GetElement(i) } {
            if let Ok(bstr) = unsafe { range.GetText(-1) } {
                let s = bstr.to_string();
                if !s.trim().is_empty() {
                    parts.push(s);
                }
            }
        }
    }
    let joined = parts.join("\n").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

pub fn read_passive(ctx: Option<&TargetCtx>) -> Option<String> {
    let cursor = ctx.and_then(|c| c.cursor);
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if uia_worker()
        .send(UiaRequest {
            cursor,
            reply: reply_tx,
        })
        .is_err()
    {
        return None;
    }
    reply_rx.recv_timeout(UIA_TIMEOUT).ok().flatten()
}

fn wait_modifiers_released(max_wait: Duration) {
    let deadline = Instant::now() + max_wait;
    let mods = [
        VK_CONTROL as i32,
        VK_MENU as i32,
        VK_SHIFT as i32,
        VK_LWIN as i32,
        VK_RWIN as i32,
    ];
    while Instant::now() < deadline {
        let any_down = mods
            .iter()
            .any(|&vk| (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0);
        if !any_down {
            return;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
}

fn send_ctrl_insert() {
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
        make(VK_INSERT, 0),
        make(VK_INSERT, KEYEVENTF_KEYUP),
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

pub fn copy_fallback(ctx: Option<&TargetCtx>) -> Option<String> {
    let fg = unsafe { GetForegroundWindow() };
    if let Some(c) = ctx {
        if c.hwnd != 0 && (fg as isize) != c.hwnd {
            // Focus moved away from the original window; do not send keys elsewhere.
            return None;
        }
        if is_terminal_process(&c.process_name) {
            return None;
        }
    } else if !fg.is_null() {
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(fg, &mut pid);
        }
        if is_terminal_process(&process_name_for_pid(pid)) {
            return None;
        }
    }

    wait_modifiers_released(Duration::from_millis(300));

    let prev_clip = read_clipboard();
    let seq_before = unsafe { GetClipboardSequenceNumber() };

    send_ctrl_insert();

    let mut changed = false;
    for _ in 0..14 {
        std::thread::sleep(Duration::from_millis(15));
        if unsafe { GetClipboardSequenceNumber() } != seq_before {
            changed = true;
            break;
        }
    }
    if !changed {
        return None;
    }

    let copied = read_clipboard();
    if !prev_clip.is_empty() && prev_clip != copied {
        let _ = write_clipboard_private(&prev_clip);
    }
    if copied.is_empty() {
        None
    } else {
        Some(copied)
    }
}
