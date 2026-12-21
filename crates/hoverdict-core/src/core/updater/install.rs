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

pub(super) fn stage_and_schedule_replace(
    extracted_bin: &Path,
    tmp_dir: &Path,
    new_version: &str,
    open_settings_after: bool,
) -> Result<(), String> {
    let target_exe = resolve_target_exe()?;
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
