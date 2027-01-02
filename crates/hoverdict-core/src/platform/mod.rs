#[cfg(target_os = "macos")]
pub(crate) mod apple;
#[cfg(target_os = "macos")]
pub use apple::{reset_selected_permissions, set_accessory_activation_policy, TccResetOutcome};
pub mod clipboard;
pub mod cursor;
pub mod hotkeys;
pub mod ipc;
pub mod ocr;
pub mod screencast;
pub mod selection;
pub mod tts;

#[cfg(target_os = "windows")]
#[must_use]
pub(crate) struct ComApartment(std::marker::PhantomData<std::rc::Rc<()>>);

#[cfg(target_os = "windows")]
impl ComApartment {
    // Never move this guard across threads or hold it across an await.
    pub(crate) fn enter() -> Option<Self> {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // S_FALSE also adds a reference. A failed call must not be balanced.
        if status.is_ok() {
            Some(Self(std::marker::PhantomData))
        } else {
            None
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Com::CoUninitialize() }
    }
}

#[cfg(not(target_os = "windows"))]
use std::process::Command;

#[cfg(target_os = "linux")]
pub fn is_wayland() -> bool {
    let st = std::env::var("XDG_SESSION_TYPE")
        .unwrap_or_default()
        .to_lowercase();
    st == "wayland" || (st.is_empty() && std::env::var_os("WAYLAND_DISPLAY").is_some())
}

pub fn desktop_env() -> String {
    #[cfg(target_os = "linux")]
    {
        let raw = format!(
            "{} {}",
            std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
            std::env::var("DESKTOP_SESSION").unwrap_or_default()
        )
        .to_lowercase();
        if raw.contains("gnome") || raw.contains("ubuntu") {
            "gnome".into()
        } else if raw.contains("kde") || raw.contains("plasma") {
            "kde".into()
        } else if raw.contains("hyprland") {
            "hyprland".into()
        } else if raw.contains("sway") {
            "sway".into()
        } else {
            "other".into()
        }
    }
    #[cfg(target_os = "windows")]
    {
        "windows".into()
    }
    #[cfg(target_os = "macos")]
    {
        "macos".into()
    }
}

pub fn detect_system_dark_mode() -> bool {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    static CACHE: OnceLock<Mutex<Option<(bool, Instant)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((dark, at)) = *guard {
            if at.elapsed() < Duration::from_secs(30) {
                return dark;
            }
        }
    }
    let dark = detect_system_dark_mode_uncached();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((dark, Instant::now()));
    }
    dark
}

fn detect_system_dark_mode_uncached() -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .output()
        {
            if out.status.success()
                && String::from_utf8_lossy(&out.stdout).contains("prefer-dark")
            {
                return true;
            }
        }
        if let Ok(out) = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "gtk-theme"])
            .output()
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout)
                    .to_lowercase()
                    .contains("dark");
            }
        }
        false
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
            .map(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout)
                        .to_lowercase()
                        .contains("dark")
            })
            .unwrap_or(false)
    }

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD,
        };
        let subkey: Vec<u16> =
            "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
                .encode_utf16()
                .collect();
        let val_name: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
        let mut data: u32 = 1;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                val_name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                &mut data as *mut u32 as *mut _,
                &mut size,
            )
        };
        status == 0 && data == 0
    }
}

#[cfg(any(target_os = "windows", test))]
fn write_wide_buf(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let max_units = dst.len().saturating_sub(1);
    let mut written = 0usize;
    let mut unit_buf = [0u16; 2];
    for ch in text.chars() {
        let units = ch.encode_utf16(&mut unit_buf);
        if written + units.len() > max_units {
            break;
        }
        dst[written..written + units.len()].copy_from_slice(units);
        written += units.len();
    }
}

pub fn send_notification(title: &str, body: &str) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(mut child) = Command::new("notify-send")
            .args(["-a", "HoverDict", title, body])
            .spawn()
        {
            let _ = std::thread::Builder::new()
                .name("hd-notify-reap".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
    #[cfg(target_os = "macos")]
    {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "display notification \"{}\" with title \"{}\"",
            esc(body),
            esc(title)
        );
        if let Ok(mut child) = Command::new("osascript").args(["-e", &script]).spawn() {
            let _ = std::thread::Builder::new()
                .name("hd-notify-reap".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::Duration;
        use windows_sys::Win32::UI::Shell::{
            Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_TIP, NIIF_NONE, NIM_ADD, NIM_DELETE,
            NOTIFYICONDATAW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, LoadIconW, HWND_MESSAGE, IDI_INFORMATION,
        };

        static NOTIFY_ID: AtomicU32 = AtomicU32::new(1);
        let uid = NOTIFY_ID.fetch_add(1, Ordering::Relaxed);
        let title_owned = title.to_string();
        let body_owned = body.to_string();

        let _ = std::thread::Builder::new()
            .name("hd-win-notify".into())
            .spawn(move || unsafe {
                let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
                let hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    std::ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    return;
                }

                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = uid;
                nid.uFlags = NIF_ICON | NIF_TIP | NIF_INFO;
                nid.hIcon = LoadIconW(std::ptr::null_mut(), IDI_INFORMATION);
                nid.dwInfoFlags = NIIF_NONE;
                write_wide_buf(&mut nid.szTip, "HoverDict");
                write_wide_buf(&mut nid.szInfoTitle, &title_owned);
                write_wide_buf(&mut nid.szInfo, &body_owned);

                if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                    std::thread::sleep(Duration::from_secs(4));
                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                }
                let _ = DestroyWindow(hwnd);
            });
    }
}

#[cfg(not(target_os = "macos"))]
pub fn which(bin: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    static WHICH_CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let cache = WHICH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(bin) {
        return hit;
    }

    let found = which_uncached(bin);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(bin.to_string(), found);
    found
}

#[cfg(not(target_os = "macos"))]
fn which_uncached(bin: &str) -> bool {
    let is_exec = |p: &std::path::Path| -> bool {
        let Ok(meta) = std::fs::metadata(p) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            meta.is_file()
        }
    };

    let candidate = std::path::Path::new(bin);
    if candidate.components().count() > 1 {
        return is_exec(candidate);
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };

    #[cfg(target_os = "windows")]
    let exts: Vec<String> = {
        let has_ext = candidate.extension().is_some();
        if has_ext {
            vec![String::new()]
        } else {
            std::env::var("PATHEXT")
                .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
                .split(';')
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect()
        }
    };

    for dir in std::env::split_paths(&path_var) {
        #[cfg(target_os = "windows")]
        {
            for ext in &exts {
                let p = if ext.is_empty() {
                    dir.join(bin)
                } else {
                    dir.join(format!("{bin}{ext}"))
                };
                if is_exec(&p) {
                    return true;
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            if is_exec(&dir.join(bin)) {
                return true;
            }
        }
    }
    false
}

#[cfg(target_os = "macos")]
pub fn sync_autostart(enabled: bool, exe_path: &str, start_hidden: bool) -> Result<(), String> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute()).ok_or("无法定位用户主目录")?;
    save_agent(&home.join("Library/LaunchAgents"), enabled, exe_path, start_hidden)
        .map_err(|e| format!("无法更新登录启动项: {e}"))
}

#[cfg(target_os = "macos")]
fn save_agent(dir: &std::path::Path, enabled: bool, exe: &str, hidden: bool) -> std::io::Result<()> {
    let file = dir.join("io.github.hoverdict.macos.plist");
    if !enabled {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    if !std::path::Path::new(exe).is_absolute() || exe.chars().any(char::is_control) {
        return Err(std::io::Error::other("无效的应用路径"));
    }
    std::fs::create_dir_all(dir)?;
    let escaped = exe.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let arg = if hidden { "<string>--hidden</string>" } else { "" };
    let xml = format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>io.github.hoverdict.macos</string>
<key>ProgramArguments</key><array><string>{escaped}</string>{arg}</array>
<key>RunAtLoad</key><true/>
</dict></plist>"#);
    let tmp = dir.join(format!(".hoverdict-{}", uuid::Uuid::new_v4()));
    let result = std::fs::write(&tmp, xml).and_then(|_| std::fs::rename(&tmp, file));
    if result.is_err() { let _ = std::fs::remove_file(tmp); }
    result
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn launch_agent_handles_xml_and_io_errors() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let path = dir.join("io.github.hoverdict.macos.plist");
    save_agent(&dir, true, "/程序 A&B/<test>", true).unwrap();
    assert!(std::process::Command::new("plutil").arg("-lint").arg(&path).status().unwrap().success());
    assert!(save_agent(&path, true, "/app", false).is_err());
    save_agent(&dir, false, "", false).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[cfg(not(target_os = "macos"))]
pub fn sync_autostart(enabled: bool, exe_path: &str, start_hidden: bool) {
    #[cfg(target_os = "linux")]
    {
        let dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join(".config")
            })
            .join("autostart");
        let file = dir.join("io.github.hoverdict.desktop");
        let legacy_file = dir.join("io.github.hoverdict.linux.desktop");
        let _ = std::fs::remove_file(legacy_file);
        if !enabled {
            let _ = std::fs::remove_file(file);
            return;
        }
        let _ = std::fs::create_dir_all(&dir);
        let exec = if start_hidden {
            format!("{exe_path} --hidden")
        } else {
            exe_path.to_string()
        };
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=HoverDict\nExec={exec}\nIcon=io.github.hoverdict\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
        );
        let _ = std::fs::write(file, desktop);
    }

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
            KEY_SET_VALUE, REG_SZ,
        };
        let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0"
            .encode_utf16()
            .collect();
        let val_name: Vec<u16> = "HoverDict\0".encode_utf16().collect();
        let mut hkey: HKEY = std::ptr::null_mut();
        unsafe {
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            ) == 0
            {
                if enabled {
                    let cmd = if start_hidden {
                        format!("\"{exe_path}\" --hidden\0")
                    } else {
                        format!("\"{exe_path}\"\0")
                    };
                    let wide: Vec<u16> = cmd.encode_utf16().collect();
                    RegSetValueExW(
                        hkey,
                        val_name.as_ptr(),
                        0,
                        REG_SZ,
                        wide.as_ptr() as *const u8,
                        (wide.len() * std::mem::size_of::<u16>()) as u32,
                    );
                } else {
                    RegDeleteValueW(hkey, val_name.as_ptr());
                }
                RegCloseKey(hkey);
            }
        }
    }
}

/// Return the lowercase process/application name of the currently focused window, if available.
pub fn active_app_name() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return None;
            }
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut buf = vec![0u16; 512];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
            CloseHandle(handle);
            if ok == 0 || size == 0 {
                return None;
            }
            let full = String::from_utf16_lossy(&buf[..size as usize]);
            let file = std::path::Path::new(&full)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&full);
            let norm = file.trim().to_lowercase();
            if norm.is_empty() {
                None
            } else {
                Some(norm)
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if !is_wayland() && which("xdotool") {
            if let Ok(out) = Command::new("xdotool")
                .args(["getactivewindow", "getwindowpid"])
                .output()
            {
                if out.status.success() {
                    let pid = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !pid.is_empty() {
                        if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
                            let norm = comm.trim().to_lowercase();
                            if !norm.is_empty() {
                                return Some(norm);
                            }
                        }
                    }
                }
            }
        }
        if which("hyprctl") {
            if let Ok(out) = Command::new("hyprctl").args(["activewindow", "-j"]).output() {
                if out.status.success() {
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                        if let Some(cls) = v.get("class").and_then(|c| c.as_str()) {
                            let norm = cls.trim().to_lowercase();
                            if !norm.is_empty() {
                                return Some(norm);
                            }
                        }
                    }
                }
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        apple::identity()
    }
}

/// Returns true if `blacklist` is non-empty and the current foreground app matches any entry.
pub fn is_app_blacklisted(blacklist: &[String]) -> bool {
    if blacklist.is_empty() {
        return false;
    }
    let app = active_app_name();
    selection_source_blocked(blacklist, app.as_deref())
}

/// With an active deny list, unknown sources cannot safely be sent for translation.
pub(crate) fn selection_source_blocked(blacklist: &[String], app: Option<&str>) -> bool {
    if blacklist.iter().all(|e| e.trim().is_empty()) { return false }
    let Some(app) = app.filter(|s| !s.is_empty()) else {
        static WARN: std::sync::Once = std::sync::Once::new();
        WARN.call_once(|| send_notification("HoverDict", "无法确认前台应用，已暂停自动取词"));
        return true;
    };
    blacklist.iter().any(|entry| {
        let e = entry.trim().to_lowercase();
        !e.is_empty() && app.contains(&e)
    })
}

/// Return a sorted, deduplicated list of currently running GUI application names
/// so the user can pick apps directly into the blacklist in Settings.
pub fn list_running_apps() -> Vec<String> {
    let mut set = std::collections::BTreeSet::<String>::new();

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
        };

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> i32 {
            if IsWindowVisible(hwnd) == 0 || GetWindowTextLengthW(hwnd) == 0 {
                return 1;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return 1;
            }
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return 1;
            }
            let mut buf = [0u16; 512];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
            CloseHandle(handle);
            if ok != 0 && size > 0 {
                let full = String::from_utf16_lossy(&buf[..size as usize]);
                let name = std::path::Path::new(&full)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&full)
                    .trim()
                    .to_lowercase();
                if !name.is_empty()
                    && !matches!(
                        name.as_str(),
                        "hoverdict"
                            | "applicationframehost"
                            | "textinputhost"
                            | "shellexperiencehost"
                            | "searchhost"
                            | "startmenuexperiencehost"
                            | "systemsettings"
                            | "lockapp"
                    )
                {
                    let out = &mut *(lparam as *mut std::collections::BTreeSet<String>);
                    out.insert(name);
                }
            }
            1
        }

        unsafe {
            EnumWindows(Some(enum_cb), (&mut set as *mut _) as LPARAM);
        }
    }

    #[cfg(target_os = "linux")]
    {
        let ignore_prefix = [
            "hoverdict",
            "gnome-shell",
            "xdg-desktop-portal",
            "ibus-",
            "fcitx",
            "pipewire",
            "wireplumber",
            "dbus-",
            "systemd",
            "gvfs",
            "at-spi",
            "gsd-",
            "evolution-",
            "mutter",
            "kwin",
            "plasmashell",
            "polkit",
        ];
        let keep_name = |raw: &str| -> Option<String> {
            let norm = raw.trim().to_lowercase();
            if norm.is_empty() || norm.len() > 48 {
                return None;
            }
            if ignore_prefix.iter().any(|p| norm.starts_with(p)) {
                return None;
            }
            Some(norm)
        };

        if which("hyprctl") {
            if let Ok(out) = Command::new("hyprctl").args(["clients", "-j"]).output() {
                if out.status.success() {
                    if let Ok(arr) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) {
                        for item in arr {
                            if let Some(cls) = item.get("class").and_then(|c| c.as_str()) {
                                if let Some(n) = keep_name(cls) {
                                    set.insert(n);
                                }
                            }
                        }
                    }
                }
            }
        }
        if set.is_empty() && which("wmctrl") {
            if let Ok(out) = Command::new("wmctrl").args(["-lx"]).output() {
                if out.status.success() {
                    for line in String::from_utf8_lossy(&out.stdout).lines() {
                        if let Some(cls) = line.split_whitespace().nth(2) {
                            let app = cls.split('.').next().unwrap_or(cls);
                            if let Some(n) = keep_name(app) {
                                set.insert(n);
                            }
                        }
                    }
                }
            }
        }
        if set.is_empty() {
            if let Ok(entries) = std::fs::read_dir("/proc") {
                for entry in entries.flatten() {
                    let fname = entry.file_name();
                    let s = fname.to_string_lossy();
                    if !s.chars().all(|c| c.is_ascii_digit()) {
                        continue;
                    }
                    let base = entry.path();
                    if let Ok(env_bytes) = std::fs::read(base.join("environ")) {
                        let env_str = String::from_utf8_lossy(&env_bytes);
                        if env_str.contains("DISPLAY=") || env_str.contains("WAYLAND_DISPLAY=") {
                            if let Ok(comm) = std::fs::read_to_string(base.join("comm")) {
                                if let Some(n) = keep_name(&comm) {
                                    set.insert(n);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for name in apple::apps().lines() {
            let norm = name.trim().to_lowercase();
            if !norm.is_empty() && norm != "hoverdict" {
                set.insert(norm);
            }
        }
    }

    set.into_iter().collect()
}

/// Validate that `raw` is a safe `http://` or `https://` URL before launching a browser.
pub fn validate_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed).map_err(|_| "无效的链接格式".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("仅支持打开 http/https 链接".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("链接缺少有效域名".to_string());
    }
    Ok(parsed.into())
}

/// Open an `http://` or `https://` URL in the system default browser without invoking a shell.
pub fn open_http_url(raw: &str) -> Result<(), String> {
    let safe_url = validate_http_url(raw)?;

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = safe_url.encode_utf16().chain(std::iter::once(0)).collect();
        let ret = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        } as isize;
        if ret <= 32 {
            return Err(format!("打开浏览器失败（错误码 {ret}）"));
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&safe_url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败：{e}"))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&safe_url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败：{e}"))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = safe_url;
        Err("当前平台不支持打开链接".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_write_wide_buf_truncates_safely() {
        let mut buf = [0xFFFFu16; 5];
        write_wide_buf(&mut buf, "HoverDict");
        assert_eq!(buf[4], 0);
        assert_eq!(String::from_utf16_lossy(&buf[..4]), "Hove");

        // Surrogate pair (🎉 = 2 UTF-16 code units) must not be split across buffer end
        let mut buf2 = [0u16; 4]; // capacity 3 units + NUL
        write_wide_buf(&mut buf2, "ab🎉c");
        assert_eq!(buf2[3], 0);
        assert_eq!(String::from_utf16_lossy(&buf2[..2]), "ab");
        assert_eq!(buf2[2], 0);
    }

    #[test]
    fn test_validate_http_url_only_allows_http_and_https() {
        assert_eq!(
            validate_http_url("https://github.com/IOputting/HoverDict").unwrap(),
            "https://github.com/IOputting/HoverDict"
        );
        assert!(validate_http_url("http://example.com/a?b=1").is_ok());
        assert!(validate_http_url("file:///C:/Windows/System32/calc.exe").is_err());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("not a url").is_err());
    }
}
