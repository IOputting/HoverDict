use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{
    CoCreateInstance, CLSCTX_INPROC_SERVER,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    UIA_DataItemControlTypeId, UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId,
    UIA_TabItemControlTypeId, UIA_TextPatternId, UIA_TreeItemControlTypeId,
};
use windows_sys::Win32::Foundation::{HWND, POINT as SysPoint};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VK_CONTROL, VK_INSERT, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetCursorInfo, GetForegroundWindow, GetWindowThreadProcessId,
    LoadCursorW, WindowFromPoint, CURSORINFO, CURSOR_SHOWING, GA_ROOT, IDC_IBEAM,
};

use crate::platform::clipboard::{
    read_clipboard, win_clear_clipboard, win_restore_clipboard_formats, win_snapshot_clipboard,
    write_clipboard_private, WinClipboardSnap,
};

use super::{HoverUiaResult, PassiveSelection, TargetCtx};

const UIA_TIMEOUT: Duration = Duration::from_millis(250);

/// Returns true if the current OS mouse cursor is the standard I-beam text cursor.
pub fn is_text_cursor() -> bool {
    static IBEAM_HANDLE: OnceLock<isize> = OnceLock::new();
    let ibeam = *IBEAM_HANDLE
        .get_or_init(|| unsafe { LoadCursorW(std::ptr::null_mut(), IDC_IBEAM) as isize });
    if ibeam == 0 {
        return false;
    }
    unsafe {
        let mut ci: CURSORINFO = std::mem::zeroed();
        ci.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
        if GetCursorInfo(&mut ci) == 0 || (ci.flags & CURSOR_SHOWING) == 0 {
            return false;
        }
        ci.hCursor as isize == ibeam
    }
}

/// Returns true when the foreground window is Desktop, Taskbar, or a screenshot overlay.
fn hwnd_class_name(hwnd: HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

pub fn is_non_text_foreground() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    let cls = hwnd_class_name(fg);
    matches!(
        cls.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
    )
}

pub fn capture_target_ctx(cursor: Option<(i32, i32)>) -> TargetCtx {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    let mut pid: u32 = 0;
    if !hwnd.is_null() {
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
    }
    // Keyboard triggers have no gesture coordinates. UIA focus is often on a
    // browser container, so also try the text element under the pointer, but
    // only if it belongs to the foreground window.
    let cursor = cursor.or_else(|| {
        let (x, y) = crate::platform::cursor::query_pointer_fast()?;
        let child = unsafe { WindowFromPoint(SysPoint { x, y }) };
        (!hwnd.is_null() && unsafe { GetAncestor(child, GA_ROOT) } == hwnd).then_some((x, y))
    });
    TargetCtx {
        hwnd: hwnd as isize,
        pid,
        cursor,
    }
}

/// Returns true when the screen point (x, y) is over the Windows Desktop wallpaper or desktop icon list.
pub fn is_desktop_point(x: i32, y: i32) -> bool {
    let hwnd = unsafe { WindowFromPoint(SysPoint { x, y }) };
    if hwnd.is_null() {
        return false;
    }
    let cls = hwnd_class_name(hwnd);
    if matches!(cls.as_str(), "Progman" | "WorkerW") {
        return true;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    matches!(hwnd_class_name(root).as_str(), "Progman" | "WorkerW")
}

/// Returns true when the cursor (x, y) is over a known text-bearing application window
/// (browsers, Electron/VS Code, editors, terminals, PDF viewers, chat apps) where custom
/// cursors or link/margin drag starts may not report standard system `IDC_IBEAM`, while
/// still excluding Desktop, Taskbar, and Explorer file lists.
pub fn is_likely_text_surface(x: i32, y: i32) -> bool {
    let hwnd = unsafe { WindowFromPoint(SysPoint { x, y }) };
    if hwnd.is_null() {
        return false;
    }
    let cls = hwnd_class_name(hwnd);
    if matches!(cls.as_str(), "Progman" | "WorkerW") {
        return false;
    }
    let root_cls = hwnd_class_name(unsafe { GetAncestor(hwnd, GA_ROOT) });
    // Explicitly reject Explorer file lists, taskbar, and shell surfaces
    if matches!(
        root_cls.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "CabinetWClass"
            | "ExploreWClass"
    ) || matches!(cls.as_str(), "SysListView32" | "DirectUIHWND")
    {
        return false;
    }
    // Known browser / Electron / terminal / editor / Office / Qt / WPF / reader / chat classes
    matches!(
        root_cls.as_str(),
        "Chrome_WidgetWin_1"
            | "Chrome_WidgetWin_0"
            | "MozillaWindowClass"
            | "ApplicationFrameWindow"
            | "WinUIDesktopWin32WindowClass"
            | "CASCADIA_HOSTING_WINDOW_CLASS"
            | "ConsoleWindowClass"
            | "mintty"
            | "Notepad"
            | "Notepad++"
            | "PX_WINDOW_CLASS"
            | "SunAwtFrame"
            | "WeChatMainWndForPC"
            | "TXGuiFoundation"
            | "SUMATRA_PDF_FRAME"
            | "AcrobatSDIWindow"
            | "OpusApp"
            | "XLMAIN"
            | "PPTFrameClass"
            | "WPSOffice"
    ) || root_cls.starts_with("Qt5QWindow")
        || root_cls.starts_with("Qt6QWindow")
        || root_cls.starts_with("HwndWrapper[")
        || root_cls.starts_with("Foxit")
        || root_cls.starts_with("CAJViewer")
        || root_cls.starts_with("KSO")
        || root_cls.starts_with("Afx:")
        || root_cls.contains("Editor")
        || cls.starts_with("Chrome_RenderWidgetHostHWND")
        || cls.contains("Edit")
        || cls.contains("RichEdit")
        || cls.contains("Scintilla")
        || cls.contains("WebView")
        || cls.contains("Document")
        || cls.contains("RenderWidget")
        || cls.contains("Text")
}

enum UiaRequest {
    Selection {
        cursor: Option<(i32, i32)>,
        deadline: Instant,
        reply: mpsc::SyncSender<PassiveSelection>,
    },
    SelectionBounds {
        cursor: Option<(i32, i32)>,
        deadline: Instant,
        reply: mpsc::SyncSender<Option<[i32; 4]>>,
    },
    HoverElement {
        x: i32,
        y: i32,
        deadline: Instant,
        reply: mpsc::SyncSender<HoverUiaResult>,
    },
}

static UIA_WORKER: OnceLock<mpsc::SyncSender<UiaRequest>> = OnceLock::new();

/// Eagerly spawn the UIA COM worker thread at startup so the first selection
/// gesture or hotkey after launch never stalls on `CoCreateInstance(&CUIAutomation)`.
pub fn prewarm() {
    let _ = uia_worker();
}

fn uia_worker() -> &'static mpsc::SyncSender<UiaRequest> {
    UIA_WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<UiaRequest>(8);
        let _ = std::thread::Builder::new()
            .name("hd-uia-worker".into())
            .spawn(move || {
                let Some(_com) = crate::platform::ComApartment::enter() else {
                    return;
                };
                let uia: Option<IUIAutomation> =
                    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
                while let Ok(req) = rx.recv() {
                    match req {
                        UiaRequest::Selection {
                            cursor,
                            deadline,
                            reply,
                        } => {
                            if Instant::now() > deadline {
                                continue;
                            }
                            let result = uia
                                .as_ref()
                                .map(|u| query_uia_selection(u, cursor))
                                .unwrap_or(PassiveSelection::Unavailable);
                            let _ = reply.try_send(result);
                        }
                        UiaRequest::SelectionBounds {
                            cursor,
                            deadline,
                            reply,
                        } => {
                            if Instant::now() > deadline {
                                continue;
                            }
                            let result = uia
                                .as_ref()
                                .and_then(|u| query_uia_selection_bounds(u, cursor));
                            let _ = reply.try_send(result);
                        }
                        UiaRequest::HoverElement {
                            x,
                            y,
                            deadline,
                            reply,
                        } => {
                            if Instant::now() > deadline {
                                continue;
                            }
                            let result = uia
                                .as_ref()
                                .map(|u| query_uia_hover(u, x, y))
                                .unwrap_or_default();
                            let _ = reply.try_send(result);
                        }
                    }
                }
            });
        tx
    })
}

fn is_hover_label_control(elem: &IUIAutomationElement) -> bool {
    let Ok(ct) = (unsafe { elem.CurrentControlType() }) else {
        return false;
    };
    // Restrict direct UIA hover lookup to native list/tree/menu/tab/data items
    // (desktop icons, Explorer items, menus, tabs) so web aria-labels on buttons/links/text
    // never override visual OCR of the exact word under the cursor.
    ct == UIA_ListItemControlTypeId
        || ct == UIA_MenuItemControlTypeId
        || ct == UIA_TabItemControlTypeId
        || ct == UIA_TreeItemControlTypeId
        || ct == UIA_DataItemControlTypeId
}

fn is_desktop_container_name(name: &str) -> bool {
    let t = name.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("desktop")
        || t.eq_ignore_ascii_case("folderview")
        || t.eq_ignore_ascii_case("program manager")
        || t == "桌面"
}

fn query_uia_hover(uia: &IUIAutomation, x: i32, y: i32) -> HoverUiaResult {
    let Ok(elem) = (unsafe { uia.ElementFromPoint(POINT { x, y }) }) else {
        return HoverUiaResult::default();
    };
    let on_desktop = is_desktop_point(x, y);

    // 1. Direct match on supported native label controls (ListItem/MenuItem/TabItem/TreeItem/DataItem),
    //    or on Windows Desktop where icon labels have no web aria-label ambiguity.
    if is_hover_label_control(&elem) {
        if let Ok(name_bstr) = unsafe { elem.CurrentName() } {
            let name = name_bstr.to_string();
            if !on_desktop || !is_desktop_container_name(&name) {
                let parsed = super::parse_uia_hover_name(&name);
                if parsed.direct_word.is_some() || !parsed.context_words.is_empty() {
                    return parsed;
                }
            }
        }
    }

    // 2. Walk up to 3 ancestor levels (via RawViewWalker, falling back to ControlViewWalker)
    //    because desktop icons and Explorer/tree items often hit a child Text/Image/Group element.
    let walker_opt = unsafe { uia.RawViewWalker().or_else(|_| uia.ControlViewWalker()) }.ok();
    if let Some(walker) = walker_opt {
        let mut cur = elem.clone();
        for _ in 0..3 {
            let Ok(parent) = (unsafe { walker.GetParentElement(&cur) }) else {
                break;
            };
            if is_hover_label_control(&parent) {
                if let Ok(name_bstr) = unsafe { parent.CurrentName() } {
                    let name = name_bstr.to_string();
                    if !on_desktop || !is_desktop_container_name(&name) {
                        let parsed = super::parse_uia_hover_name(&name);
                        if parsed.direct_word.is_some() || !parsed.context_words.is_empty() {
                            return parsed;
                        }
                    }
                }
            }
            cur = parent;
        }
    }

    // 3. On Windows Desktop, if the leaf element itself carries a valid non-container Name
    //    (e.g. a SysListView32 text item), use it directly.
    if on_desktop {
        if let Ok(name_bstr) = unsafe { elem.CurrentName() } {
            let name = name_bstr.to_string();
            if !is_desktop_container_name(&name) {
                return super::parse_uia_hover_name(&name);
            }
        }
    }

    HoverUiaResult::default()
}

pub fn read_hover_uia(x: i32, y: i32) -> HoverUiaResult {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    let timeout = Duration::from_millis(120);
    if uia_worker()
        .try_send(UiaRequest::HoverElement {
            x,
            y,
            deadline: Instant::now() + timeout,
            reply: reply_tx,
        })
        .is_err()
    {
        return HoverUiaResult::default();
    }
    reply_rx.recv_timeout(timeout).unwrap_or_default()
}

fn query_uia_selection_bounds(uia: &IUIAutomation, cursor: Option<(i32, i32)>) -> Option<[i32; 4]> {
    let rect_of = |elem: &IUIAutomationElement| -> Option<[i32; 4]> {
        let r = unsafe { elem.CurrentBoundingRectangle().ok()? };
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if (40..=2400).contains(&w) && (12..=1600).contains(&h) {
            Some([r.left, r.top, w, h])
        } else {
            None
        }
    };
    if let Some((x, y)) = cursor {
        if let Ok(elem) = unsafe { uia.ElementFromPoint(POINT { x, y }) } {
            if let Some(r) = rect_of(&elem) {
                return Some(r);
            }
        }
    }
    if let Ok(elem) = unsafe { uia.GetFocusedElement() } {
        if let Some(r) = rect_of(&elem) {
            return Some(r);
        }
    }
    None
}

pub fn read_selection_container_rect(ctx: Option<&TargetCtx>) -> Option<[i32; 4]> {
    let cursor = ctx.and_then(|c| c.cursor);
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    let timeout = Duration::from_millis(80);
    if uia_worker()
        .try_send(UiaRequest::SelectionBounds {
            cursor,
            deadline: Instant::now() + timeout,
            reply: reply_tx,
        })
        .is_err()
    {
        return None;
    }
    reply_rx.recv_timeout(timeout).ok().flatten()
}

fn query_uia_selection(uia: &IUIAutomation, cursor: Option<(i32, i32)>) -> PassiveSelection {
    let mut focused_empty = false;
    if let Ok(elem) = unsafe { uia.GetFocusedElement() } {
        match extract_text_pattern(&elem) {
            PassiveSelection::Selected(txt) => return PassiveSelection::Selected(txt),
            PassiveSelection::Empty => focused_empty = true,
            PassiveSelection::Unavailable => {}
        }
    }
    if let Some((x, y)) = cursor {
        if let Ok(elem) = unsafe { uia.ElementFromPoint(POINT { x, y }) } {
            return extract_text_pattern(&elem);
        }
    }
    if focused_empty {
        PassiveSelection::Empty
    } else {
        PassiveSelection::Unavailable
    }
}

fn extract_text_pattern(
    elem: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> PassiveSelection {
    let Ok(pat_unk) = (unsafe { elem.GetCurrentPattern(UIA_TextPatternId) }) else {
        return PassiveSelection::Unavailable;
    };
    let Ok(pat): Result<IUIAutomationTextPattern, _> = pat_unk.cast() else {
        return PassiveSelection::Unavailable;
    };
    let Ok(ranges) = (unsafe { pat.GetSelection() }) else {
        return PassiveSelection::Unavailable;
    };
    let Ok(count) = (unsafe { ranges.Length() }) else {
        return PassiveSelection::Unavailable;
    };
    if count <= 0 {
        return PassiveSelection::Empty;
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
        PassiveSelection::Empty
    } else {
        PassiveSelection::Selected(joined)
    }
}

pub fn read_passive_status(ctx: Option<&TargetCtx>) -> PassiveSelection {
    let cursor = ctx.and_then(|c| c.cursor);
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if uia_worker()
        .try_send(UiaRequest::Selection {
            cursor,
            deadline: Instant::now() + UIA_TIMEOUT,
            reply: reply_tx,
        })
        .is_err()
    {
        return PassiveSelection::Unavailable;
    }
    reply_rx
        .recv_timeout(UIA_TIMEOUT)
        .unwrap_or(PassiveSelection::Unavailable)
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

fn send_ctrl_key(vk_key: u16) {
    let make = |vk: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: crate::platform::hotkeys::HOVERDICT_SYNTHETIC_EXTRA_INFO,
            },
        },
    };
    let inputs = [
        make(VK_CONTROL, 0),
        make(vk_key, 0),
        make(vk_key, KEYEVENTF_KEYUP),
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

fn process_stem_for_hwnd(hwnd: HWND) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if hwnd.is_null() {
        return String::new();
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 {
        return String::new();
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) };
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 || size == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    std::path::Path::new(&full)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

fn is_terminal_window(hwnd: HWND) -> bool {
    let cls = hwnd_class_name(hwnd);
    if matches!(
        cls.as_str(),
        "CASCADIA_HOSTING_WINDOW_CLASS"
            | "ConsoleWindowClass"
            | "mintty"
            | "VirtualConsoleClass"
            | "PuTTY"
            | "Alacritty"
            | "org.wezfurlong.wezterm"
    ) {
        return true;
    }
    let proc_name = process_stem_for_hwnd(hwnd);
    matches!(
        proc_name.as_str(),
        "cmd"
            | "powershell"
            | "pwsh"
            | "windowsterminal"
            | "wt"
            | "mintty"
            | "conhost"
            | "alacritty"
            | "wezterm-gui"
            | "putty"
            | "xshell"
            | "tabby"
            | "warp"
            | "mobaxterm"
            | "hyper"
            | "kitty"
    )
}

pub fn copy_fallback(ctx: Option<&TargetCtx>) -> Option<String> {
    static COPY_FALLBACK_LOCK: Mutex<()> = Mutex::new(());
    let _copy_guard = COPY_FALLBACK_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    let target_matches = || {
        if crate::game::active() {
            return false;
        }
        let fg = unsafe { GetForegroundWindow() };
        match ctx {
            Some(c) if c.hwnd != 0 => (fg as isize) == c.hwnd,
            _ => true,
        }
    };
    if !target_matches() {
        return None;
    }

    wait_modifiers_released(Duration::from_millis(300));
    if !target_matches() {
        // Focus moved away while waiting for modifiers to release; do not send keys elsewhere.
        return None;
    }

    let seq_before = unsafe { GetClipboardSequenceNumber() };
    let prev_snap = win_snapshot_clipboard();
    if matches!(prev_snap, WinClipboardSnap::Unavailable) {
        return None;
    }
    if seq_before == 0 || !target_matches() || unsafe { GetClipboardSequenceNumber() } != seq_before {
        return None;
    }

    // 1. Try Ctrl+Insert first: copies in standard Win32 apps and terminals without
    //    ever sending Ctrl+C (SIGINT).
    crate::platform::hotkeys::suppress_synthetic_input(260);
    send_ctrl_key(VK_INSERT);

    let mut seq_after = seq_before;
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(12));
        let cur = unsafe { GetClipboardSequenceNumber() };
        if cur != seq_before {
            seq_after = cur;
            break;
        }
    }

    // 2. Many modern apps (Electron, WebView2, Typora, Notion, Qt, WinUI3, PDF readers)
    //    do not bind Ctrl+Insert to Copy. Fall back to Ctrl+C for non-terminal windows.
    if seq_after == seq_before && target_matches() {
        let fg = unsafe { GetForegroundWindow() };
        if !is_terminal_window(fg) {
            const VK_C: u16 = 0x43;
            crate::platform::hotkeys::suppress_synthetic_input(260);
            send_ctrl_key(VK_C);
            for _ in 0..12 {
                std::thread::sleep(Duration::from_millis(12));
                let cur = unsafe { GetClipboardSequenceNumber() };
                if cur != seq_before {
                    seq_after = cur;
                    break;
                }
            }
        }
    }
    if seq_after == seq_before {
        return None;
    }

    let copied_raw = crate::platform::clipboard::during_probe(seq_after, || {
        let value = read_clipboard();
        // Both read and restore re-check sequence ownership after OpenClipboard.
        if unsafe { GetClipboardSequenceNumber() } != seq_after {
            return None;
        }
        match prev_snap {
            WinClipboardSnap::Empty => {
                let _ = win_clear_clipboard();
            }
            WinClipboardSnap::Text(text) => {
                if text != value {
                    let _ = write_clipboard_private(&text);
                }
            }
            WinClipboardSnap::Formats(formats) => {
                let _ = win_restore_clipboard_formats(&formats);
            }
            WinClipboardSnap::Unavailable => {}
        }
        target_matches().then_some(value)
    })?;
    let trimmed = copied_raw.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}
