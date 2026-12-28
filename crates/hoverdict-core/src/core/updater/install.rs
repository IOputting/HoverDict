use std::path::{Path, PathBuf};

#[cfg(any(target_os = "windows", test))]
fn strip_windows_verbatim_prefix(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

fn resolve_target_exe() -> Result<PathBuf, String> {
    let raw = std::env::current_exe().map_err(|e| format!("无法获取当前应用路径: {e}"))?;
    #[cfg(target_os = "windows")]
    {
        Ok(strip_windows_verbatim_prefix(&raw))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(std::fs::canonicalize(&raw).unwrap_or(raw))
    }
}

pub(super) fn expected_asset_name() -> Option<&'static str> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("HoverDict-windows-x86_64.zip")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("HoverDict-linux-x86_64.tar.gz")
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some("HoverDict-macos-arm64.tar.gz")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some("HoverDict-macos-x86_64.tar.gz")
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
    )))]
    {
        None
    }
}

pub(super) fn binary_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "hoverdict.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "hoverdict"
    }
}

pub(super) fn extract_archive(archive_path: &Path, extract_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(extract_dir).map_err(|e| format!("创建临时解压目录失败: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let esc = |p: &Path| p.to_string_lossy().replace('\'', "''");
        let ps = format!(
            "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory('{}', '{}')",
            esc(archive_path),
            esc(extract_dir)
        );
        let status = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &ps,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| format!("调用 PowerShell 解压失败: {e}"))?;
        if !status.success() {
            return Err("解压更新包失败".into());
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let status = std::process::Command::new("tar")
            .args(["-xzf"])
            .arg(archive_path)
            .arg("-C")
            .arg(extract_dir)
            .status()
            .map_err(|e| format!("调用 tar 解压失败: {e}"))?;
        if !status.success() {
            return Err("解压更新包失败".into());
        }
    }

    let bin = binary_filename();
    for candidate in [
        extract_dir.join(bin),
        extract_dir.join("HoverDict").join(bin),
    ] {
        if candidate.is_file() {
            let meta = std::fs::metadata(&candidate)
                .map_err(|e| format!("读取解压文件信息失败: {e}"))?;
            if meta.len() < 100 * 1024 {
                return Err("下载的更新包内容异常（文件过小）".into());
            }
            return Ok(candidate);
        }
    }

    Err(format!("更新包中未找到 {bin}"))
}

#[cfg(any(target_os = "macos", test))]
fn enclosing_app(exe: &Path) -> Option<&Path> {
    let bundle = exe.ancestors().nth(3)?;
    (bundle.extension()? == "app" && exe.ends_with("Contents/MacOS/hoverdict")).then_some(bundle)
}

#[cfg(target_os = "macos")]
fn matches_bundle(app: &Path, version: Option<&str>) -> bool {
    let plist = app.join("Contents/Info.plist");
    let has = |field: &str, expected: &str| {
        std::process::Command::new("/usr/bin/plutil")
            .args(["-extract", field, "raw", "-o", "-"])
            .arg(&plist)
            .output()
            .is_ok_and(|out| out.status.success()
                && String::from_utf8_lossy(&out.stdout).trim() == expected)
    };
    has("CFBundleIdentifier", "io.github.hoverdict.macos")
        && has("CFBundleExecutable", "hoverdict")
        && version.is_none_or(|v| has("CFBundleShortVersionString", v))
}

#[cfg(target_os = "macos")]
fn swap_apps(staged: &Path, target: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let a = std::ffi::CString::new(staged.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let b = std::ffi::CString::new(target.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: both paths are NUL-terminated and valid for this syscall.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(format!("无法交换应用包，请将应用移至可写目录: {}", std::io::Error::last_os_error()))
    }
}

#[cfg(target_os = "macos")]
fn replace_app(target: &Path, source: &Path, version: &str, show: bool) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    use std::process::{Command, Stdio};

    // The archive passed Minisign + SHA-256 verification upstream. Copy and
    // validate the entire app on the destination volume before swapping names.
    let parent = target.parent().ok_or("无法定位应用目录")?;
    let staged = parent.join(format!(".hoverdict-{}.app", uuid::Uuid::new_v4()));
    if !matches_bundle(target, None) {
        return Err("当前应用标识不匹配，已取消自动更新".into());
    }
    let valid = source.join("Contents/MacOS/hoverdict").is_file()
        && source.join("Contents/Helpers/macos_ocr_helper").is_file()
        && Command::new("/usr/bin/ditto").arg(source).arg(&staged)
            .status().is_ok_and(|s| s.success())
        && matches_bundle(&staged, Some(version))
        && Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"])
            .arg(&staged).status().is_ok_and(|s| s.success());
    if !valid {
        let _ = std::fs::remove_dir_all(&staged);
        return Err("未找到完整可验证的应用包，原版已保留，请从 Releases 手动更新".into());
    }
    let inode = staged.symlink_metadata().map_err(|e| e.to_string())?.ino();
    if let Err(e) = swap_apps(&staged, target) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(e);
    }
    let flag = if show { "--updated" } else { "--updated-silent" };
    // Run the old, known-working executable as the independent watchdog.
    if let Err(e) = Command::new(staged.join("Contents/MacOS/hoverdict"))
        .arg("--watch-app-update").arg(target).arg(flag).arg(version)
        .arg(std::process::id().to_string()).arg(inode.to_string())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
    {
        swap_apps(&staged, target)?;
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("安排重启失败，已恢复原应用: {e}"));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn launch_and_probe(
    command: &mut std::process::Command,
    timeout: std::time::Duration,
    probe: impl Fn(&str) -> bool,
) -> bool {
    use std::time::{Duration, Instant};
    let Ok(mut child) = command.spawn() else { return false };
    let pid = child.id().to_string();
    let start = Instant::now();
    let mut ready = false;
    while start.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(250));
        if !matches!(child.try_wait(), Ok(None)) {
            return false;
        }
        if probe(&pid) {
            if ready && matches!(child.try_wait(), Ok(None)) {
                // Leave the healthy app running after this short-lived watchdog exits.
                return true;
            }
            ready = true;
        } else {
            ready = false;
        }
    }
    // Only terminate our own failed child, never an unrelated IPC owner.
    let _ = child.kill();
    let _ = child.wait();
    false
}

#[cfg(target_os = "macos")]
fn finish_app_update(backup: &Path, target: &Path, healthy: bool) -> Result<(), String> {
    if !healthy {
        swap_apps(backup, target)?;
    }
    // On rollback the backup path now contains the failed build.
    std::fs::remove_dir_all(backup).map_err(|e| format!("无法清理 {}: {e}", backup.display()))
}

#[cfg(target_os = "macos")]
pub fn watch_app_update() -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;
    use std::time::{Duration, Instant};
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let [path, flag, version, pid, inode] = args.as_slice() else {
        return Err("更新参数不完整".into());
    };
    let exe = resolve_target_exe()?;
    let backup = enclosing_app(&exe).ok_or("无法定位备份应用")?;
    let target = Path::new(path);
    let is_backup = backup.file_stem().and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(".hoverdict-"))
        .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok());
    let old_pid = pid.to_str().and_then(|s| s.parse::<i32>().ok())
        .filter(|p| *p > 1).ok_or("无效的进程号")?;
    let version = version.to_str().ok_or("无效的版本号")?;
    let expected = inode.to_str().and_then(|s| s.parse::<u64>().ok()).ok_or("无效的应用标识")?;
    let previous = backup.symlink_metadata().map_err(|e| e.to_string())?.ino();
    let unchanged = || {
        target.symlink_metadata().is_ok_and(|m| m.is_dir() && m.ino() == expected)
            && backup.symlink_metadata().is_ok_and(|m| m.is_dir() && m.ino() == previous)
    };
    // SAFETY: getppid has no arguments. A fast parent exit reparents us to launchd.
    let parent = unsafe { libc::getppid() };
    if parent != old_pid && parent != 1 {
        return Err("更新进程不匹配".into());
    }
    if !is_backup || backup.parent() != target.parent() || target == backup
        || target.extension() != Some(std::ffi::OsStr::new("app"))
        || !matches!(flag.to_str(), Some("--updated" | "--updated-silent"))
        || !unchanged() || !matches_bundle(backup, None) || !matches_bundle(target, Some(version))
    {
        return Err(format!("应用路径或版本已改变，保留备份 {}", backup.display()));
    }
    let start = Instant::now();
    // SAFETY: signal zero checks existence without sending a signal.
    while unsafe { libc::kill(old_pid, 0) } == 0 {
        if start.elapsed() >= Duration::from_secs(30) {
            if unchanged() {
                swap_apps(backup, target)?;
            }
            return Err("旧进程未退出，已停止更新，请检查应用目录".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !unchanged() {
        return Err("应用已被移动，保留备份".into());
    }
    let healthy = launch_and_probe(
        Command::new(target.join("Contents/MacOS/hoverdict")).arg(flag).arg(version),
        Duration::from_secs(30),
        |pid| crate::platform::ipc::send_command("update_probe", Some(pid)),
    );
    if !unchanged() {
        return Err("启动期间应用被替换，保留备份".into());
    }
    finish_app_update(backup, target, healthy)?;
    if !healthy {
        if !Command::new("/usr/bin/open").arg(target).status().is_ok_and(|s| s.success()) {
            return Err("旧版已恢复，请手动启动".into());
        }
        return Err("新版未正常启动，已恢复旧版".into());
    }
    Ok(())
}

pub(super) fn stage_and_schedule_replace(
    extracted_bin: &Path,
    tmp_dir: &Path,
    new_version: &str,
    open_settings_after: bool,
) -> Result<(), String> {
    let target_exe = resolve_target_exe()?;
    #[cfg(target_os = "macos")]
    if let Some(bundle) = enclosing_app(&target_exe) {
        let source = extracted_bin.with_file_name("HoverDict.app");
        replace_app(bundle, &source, new_version, open_settings_after)?;
        let _ = std::fs::remove_dir_all(tmp_dir);
        return Ok(());
    }
    let parent = target_exe
        .parent()
        .ok_or_else(|| "无法确定当前应用所在目录".to_string())?;

    let staged = parent.join(format!("{}.new", binary_filename()));
    if let Err(e) = std::fs::copy(extracted_bin, &staged) {
        return Err(format!("无法写入当前应用目录（请检查权限）: {e}"));
    }

    let relaunch_flag = if open_settings_after {
        "--updated"
    } else {
        "--updated-silent"
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
        if let Err(e) = std::fs::rename(&staged, &target_exe) {
            let _ = std::fs::remove_file(&staged);
            return Err(format!("替换新版本应用失败: {e}"));
        }
        let _ = std::fs::remove_dir_all(tmp_dir);
        let _ = std::process::Command::new("sh")
            .args(["-c", "sleep 0.7; exec \"$1\" \"$2\" \"$3\"", "_"])
            .arg(&target_exe)
            .arg(relaunch_flag)
            .arg(new_version)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let esc = |p: &Path| p.to_string_lossy().replace('\'', "''");
        let esc_str = |s: &str| s.replace('\'', "''");
        let pid = std::process::id();

        let script = format!(
            "$pidToWait = {pid}\r\n\
             $target = '{}'\r\n\
             $backup = $target + '.bak'\r\n\
             $targetDir = '{}'\r\n\
             $staged = '{}'\r\n\
             $tmpDir = '{}'\r\n\
             for ($i = 0; $i -lt 60; $i++) {{\r\n\
               if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) {{ break }}\r\n\
               Start-Sleep -Milliseconds 200\r\n\
             }}\r\n\
             Start-Sleep -Milliseconds 300\r\n\
             $replaced = $false\r\n\
             for ($i = 0; $i -lt 40; $i++) {{\r\n\
               try {{\r\n\
                 if (Test-Path -LiteralPath $backup) {{ Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue }}\r\n\
                 if (Test-Path -LiteralPath $target) {{ Move-Item -LiteralPath $target -Destination $backup -Force -ErrorAction Stop }}\r\n\
                 try {{\r\n\
                   Move-Item -LiteralPath $staged -Destination $target -Force -ErrorAction Stop\r\n\
                   $replaced = $true\r\n\
                   break\r\n\
                 }} catch {{\r\n\
                   if (Test-Path -LiteralPath $backup) {{ Move-Item -LiteralPath $backup -Destination $target -Force -ErrorAction SilentlyContinue }}\r\n\
                   throw\r\n\
                 }}\r\n\
               }} catch {{\r\n\
                 Start-Sleep -Milliseconds 250\r\n\
               }}\r\n\
             }}\r\n\
             if ($replaced -and (Test-Path -LiteralPath $target)) {{\r\n\
               try {{\r\n\
                 Start-Process -FilePath $target -ArgumentList @('{}', '{}') -WorkingDirectory $targetDir -ErrorAction Stop\r\n\
                 Start-Sleep -Milliseconds 500\r\n\
                 if (Test-Path -LiteralPath $backup) {{ Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue }}\r\n\
               }} catch {{\r\n\
                 if (Test-Path -LiteralPath $backup) {{\r\n\
                   Move-Item -LiteralPath $backup -Destination $target -Force -ErrorAction SilentlyContinue\r\n\
                 }}\r\n\
               }}\r\n\
             }}\r\n\
             Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue\r\n",
            esc(&target_exe),
            esc(parent),
            esc(&staged),
            esc(tmp_dir),
            esc_str(relaunch_flag),
            esc_str(new_version),
        );

        let script_path = tmp_dir.join("apply_update.ps1");
        let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
        bom_bytes.extend_from_slice(script.as_bytes());
        std::fs::write(&script_path, &bom_bytes)
            .map_err(|e| format!("写入更新脚本失败: {e}"))?;

        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
            ])
            .arg(&script_path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动更新替换进程失败: {e}"))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_failed_launch_restores_old_bundle_and_success_retires_backup() {
        use std::process::Command;
        use std::time::Duration;
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let backup = root.join("old.app");
        let target = root.join("Test App.app");
        for healthy in [false, true] {
            std::fs::create_dir_all(&backup).unwrap();
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(backup.join("version"), "old").unwrap();
            std::fs::write(target.join("version"), "new").unwrap();
            finish_app_update(&backup, &target, healthy).unwrap();
            assert_eq!(std::fs::read_to_string(target.join("version")).unwrap(),
                if healthy { "new" } else { "old" });
            assert!(!backup.exists());
        }
        assert!(!launch_and_probe(&mut Command::new("/usr/bin/false"), Duration::from_secs(2), |_| false));
        assert!(!launch_and_probe(Command::new("/bin/sleep").arg("5"), Duration::from_millis(300), |_| false));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_update_checks_identity_and_version_before_swapping() {
        let root = std::env::temp_dir().join(format!("hd_bundle_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("Contents")).unwrap();
        let plist = root.join("Contents/Info.plist");
        let metadata = r#"<plist version="1.0"><dict>
            <key>CFBundleIdentifier</key><string>io.github.hoverdict.macos</string>
            <key>CFBundleExecutable</key><string>hoverdict</string>
            <key>CFBundleShortVersionString</key><string>1.2.3</string>
        </dict></plist>"#;
        std::fs::write(&plist, metadata).unwrap();
        assert!(matches_bundle(&root, None));
        assert!(matches_bundle(&root, Some("1.2.3")));
        assert!(!matches_bundle(&root, Some("1.2.4")));
        std::fs::write(&plist, metadata.replace("io.github.hoverdict.macos", "other.app")).unwrap();
        assert!(!matches_bundle(&root, None));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundle_updates_only_replace_an_enclosing_application() {
        let app = Path::new("/Applications/Renamed HoverDict.app");
        assert_eq!(enclosing_app(&app.join("Contents/MacOS/hoverdict")), Some(app));
        assert_eq!(enclosing_app(Path::new("/Users/me/.local/bin/hoverdict")), None);
        assert_eq!(enclosing_app(&app.join("hoverdict")), None);
    }

    #[test]
    fn test_strip_windows_verbatim_prefix() {
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\Users\i\hoverdict.exe")),
            PathBuf::from(r"C:\Users\i\hoverdict.exe")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"C:\Users\i\hoverdict.exe")),
            PathBuf::from(r"C:\Users\i\hoverdict.exe")
        );
    }

    #[test]
    fn test_extract_archive_end_to_end() {
        let root = std::env::temp_dir()
            .join(format!("hd_upd_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();

        let make_archive = |name: &str, payload: Option<usize>| -> PathBuf {
            let src_dir = root.join(format!("src_{name}"));
            let pkg_dir = src_dir.join("HoverDict");
            std::fs::create_dir_all(&pkg_dir).unwrap();
            if let Some(sz) = payload {
                std::fs::write(pkg_dir.join(binary_filename()), vec![0x7fu8; sz]).unwrap();
            } else {
                std::fs::write(pkg_dir.join("README.md"), b"empty").unwrap();
            }

            #[cfg(target_os = "windows")]
            {
                let archive = root.join(format!("{name}.zip"));
                let esc = |p: &Path| p.to_string_lossy().replace('\'', "''");
                let ps = format!(
                    "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::CreateFromDirectory('{}', '{}')",
                    esc(&src_dir),
                    esc(&archive)
                );
                let st = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps])
                    .status()
                    .expect("run ZipFile::CreateFromDirectory");
                assert!(st.success(), "ZipFile::CreateFromDirectory failed");
                archive
            }
            #[cfg(not(target_os = "windows"))]
            {
                let archive = root.join(format!("{name}.tar.gz"));
                let st = std::process::Command::new("tar")
                    .args(["-czf"])
                    .arg(&archive)
                    .arg("-C")
                    .arg(&src_dir)
                    .arg("HoverDict")
                    .status()
                    .expect("run tar");
                assert!(st.success(), "tar failed");
                archive
            }
        };

        let ok_arc = make_archive("valid", Some(128 * 1024));
        let extracted = extract_archive(&ok_arc, &root.join("out_valid")).expect("valid extract");
        assert!(extracted.is_file());
        assert_eq!(std::fs::metadata(&extracted).unwrap().len(), 128 * 1024);

        let small_arc = make_archive("small", Some(1024));
        assert!(extract_archive(&small_arc, &root.join("out_small")).is_err());

        let missing_arc = make_archive("missing", None);
        assert!(extract_archive(&missing_arc, &root.join("out_missing")).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
