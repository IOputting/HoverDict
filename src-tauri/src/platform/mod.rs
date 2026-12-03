pub mod clipboard;
pub mod cursor;
pub mod hotkeys;
pub mod ipc;
pub mod ocr;
pub mod screencast;
pub mod selection;
pub mod tts;

use std::process::Command;

pub fn is_wayland() -> bool {
    #[cfg(target_os = "linux")]
    {
        let st = std::env::var("XDG_SESSION_TYPE")
            .unwrap_or_default()
            .to_lowercase();
        st == "wayland" || (st.is_empty() && std::env::var_os("WAYLAND_DISPLAY").is_some())
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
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
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .output()
        {
            if out.status.success() {
                if String::from_utf8_lossy(&out.stdout).contains("prefer-dark") {
                    return true;
                }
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

pub fn send_notification(title: &str, body: &str) {
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("notify-send")
            .args(["-a", "HoverDict", title, body])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "display notification \"{}\" with title \"{}\"",
            esc(body),
            esc(title)
        );
        let _ = Command::new("osascript").args(["-e", &script]).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let esc = |s: &str| s.replace('\'', "''");
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $n = New-Object System.Windows.Forms.NotifyIcon; \
             $n.Icon = [System.Drawing.SystemIcons]::Information; \
             $n.Visible = $true; \
             $n.ShowBalloonTip(2500, '{}', '{}', 'None'); \
             Start-Sleep -Milliseconds 2600; $n.Dispose()",
            esc(title),
            esc(body)
        );
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

#[allow(dead_code)]
pub fn which(bin: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        return Command::new("where")
            .arg(bin)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    }
    #[cfg(not(target_os = "windows"))]
    {
        Command::new("which")
            .arg(bin)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}

/// Cross-platform login auto-start registration (Linux XDG autostart, Windows HKCU Run, macOS LaunchAgent).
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
        let file = dir.join("io.github.hoverdict.linux.desktop");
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
            "[Desktop Entry]\nType=Application\nName=HoverDict\nExec={exec}\nIcon=io.github.hoverdict.linux\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
        );
        let _ = std::fs::write(file, desktop);
    }

    #[cfg(target_os = "macos")]
    {
        let dir = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join("Library")
            .join("LaunchAgents");
        let file = dir.join("io.github.hoverdict.macos.plist");
        if !enabled {
            let _ = std::fs::remove_file(file);
            return;
        }
        let _ = std::fs::create_dir_all(&dir);
        let extra = if start_hidden {
            "\n    <string>--hidden</string>"
        } else {
            ""
        };
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
               <key>Label</key><string>io.github.hoverdict.macos</string>\n\
               <key>ProgramArguments</key>\n  <array>\n    <string>{exe_path}</string>{extra}\n  </array>\n\
               <key>RunAtLoad</key><true/>\n\
             </dict>\n</plist>\n"
        );
        let _ = std::fs::write(file, plist);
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
