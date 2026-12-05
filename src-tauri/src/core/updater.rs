use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASE_API_URL: &str = "https://api.github.com/repos/IOputting/HoverDict/releases/latest";

#[derive(Serialize, Clone, Debug)]
pub struct UpdateStatus {
    /// "up_to_date" | "updating"
    pub status: String,
    pub current_version: String,
    pub latest_version: String,
    pub message: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

pub fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn expected_asset_name() -> Option<&'static str> {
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

fn binary_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "hoverdict.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "hoverdict"
    }
}

fn extract_archive(archive_path: &Path, extract_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(extract_dir).map_err(|e| format!("创建临时解压目录失败: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let esc = |p: &Path| p.to_string_lossy().replace('\'', "''");
        let ps = format!(
            "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
            esc(archive_path),
            esc(extract_dir)
        );
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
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

fn stage_and_schedule_replace(
    extracted_bin: &Path,
    tmp_dir: &Path,
) -> Result<(), String> {
    let raw_exe = std::env::current_exe().map_err(|e| format!("无法获取当前应用路径: {e}"))?;
    let target_exe = std::fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    let parent = target_exe
        .parent()
        .ok_or_else(|| "无法确定当前应用所在目录".to_string())?;

    let staged = parent.join(format!("{}.new", binary_filename()));
    if let Err(e) = std::fs::copy(extracted_bin, &staged) {
        return Err(format!("无法写入当前应用目录（请检查权限）: {e}"));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
        if let Err(e) = std::fs::remove_file(&target_exe) {
            let _ = std::fs::remove_file(&staged);
            return Err(format!("删除旧版本应用失败: {e}"));
        }
        if let Err(e) = std::fs::rename(&staged, &target_exe) {
            return Err(format!("替换新版本应用失败: {e}"));
        }
        let _ = std::fs::remove_dir_all(tmp_dir);
        let _ = std::process::Command::new("sh")
            .args(["-c", "sleep 0.7; exec \"$1\"", "_"])
            .arg(&target_exe)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        const DETACHED_PROCESS: u32 = 0x00000008;
        let esc = |p: &Path| p.to_string_lossy().replace('\'', "''");
        let pid = std::process::id();
        let ps = format!(
            "$pidToWait = {pid}; \
             $target = '{}'; \
             $staged = '{}'; \
             $tmpDir = '{}'; \
             for ($i = 0; $i -lt 50; $i++) {{ \
               if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) {{ break }} \
               Start-Sleep -Milliseconds 200 \
             }}; \
             for ($i = 0; $i -lt 20; $i++) {{ \
               try {{ \
                 if (Test-Path -LiteralPath $target) {{ Remove-Item -LiteralPath $target -Force -ErrorAction Stop }}; \
                 Move-Item -LiteralPath $staged -Destination $target -Force -ErrorAction Stop; \
                 break \
               }} catch {{ \
                 Start-Sleep -Milliseconds 250 \
               }} \
             }}; \
             if (Test-Path -LiteralPath $target) {{ Start-Process -FilePath $target }}; \
             Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue",
            esc(&target_exe),
            esc(&staged),
            esc(tmp_dir)
        );
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .map_err(|e| format!("启动更新替换进程失败: {e}"))?;
    }

    Ok(())
}

pub async fn check_and_apply_update(http: &reqwest::Client) -> Result<UpdateStatus, String> {
    let asset_name = expected_asset_name()
        .ok_or_else(|| "当前系统架构暂不支持一键自动更新，请前往 Releases 页面手动下载".to_string())?;

    let resp = http
        .get(RELEASE_API_URL)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", format!("HoverDict/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("请求 GitHub Releases 失败: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("检查更新失败 (HTTP {})", resp.status().as_u16()));
    }

    let release: GhRelease = resp
        .json()
        .await
        .map_err(|e| format!("解析 Release 信息失败: {e}"))?;

    let latest_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();

    if !is_newer(&latest_version, CURRENT_VERSION) {
        return Ok(UpdateStatus {
            status: "up_to_date".into(),
            current_version: CURRENT_VERSION.into(),
            latest_version,
            message: format!("当前已是最新版本 (v{CURRENT_VERSION})"),
        });
    }

    let asset = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .ok_or_else(|| format!("v{latest_version} 发布中未找到适配包 {asset_name}"))?;

    let dl_resp = http
        .get(&asset.browser_download_url)
        .header("User-Agent", format!("HoverDict/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(180))
        .send()
        .await
        .map_err(|e| format!("下载 v{latest_version} 失败: {e}"))?;

    if !dl_resp.status().is_success() {
        return Err(format!(
            "下载 v{latest_version} 失败 (HTTP {})",
            dl_resp.status().as_u16()
        ));
    }

    let bytes = dl_resp
        .bytes()
        .await
        .map_err(|e| format!("读取下载数据失败: {e}"))?;
    if bytes.len() < 100 * 1024 {
        return Err("下载的安装包不完整".into());
    }

    let tmp_dir = std::env::temp_dir().join(format!("hd_update_{}", uuid::Uuid::new_v4().simple()));
    let archive_path = tmp_dir.join(asset_name);
    let extract_dir = tmp_dir.join("extracted");

    let tmp_dir_c = tmp_dir.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        std::fs::create_dir_all(&tmp_dir_c)
            .map_err(|e| format!("创建临时目录失败: {e}"))?;
        std::fs::write(&archive_path, &bytes)
            .map_err(|e| format!("写入临时更新包失败: {e}"))?;
        let extracted_bin = extract_archive(&archive_path, &extract_dir)?;
        stage_and_schedule_replace(&extracted_bin, &tmp_dir_c)
    })
    .await
    .map_err(|e| format!("更新任务异常: {e}"))?;

    if let Err(e) = res {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }

    Ok(UpdateStatus {
        status: "updating".into(),
        current_version: CURRENT_VERSION.into(),
        latest_version: latest_version.clone(),
        message: format!("已下载 v{latest_version}，正在替换并重启应用…"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_comparison() {
        assert_eq!(parse_version("v0.1.15"), Some((0, 1, 15)));
        assert_eq!(parse_version("0.1.14"), Some((0, 1, 14)));
        assert!(is_newer("v0.1.16", "0.1.15"));
        assert!(is_newer("0.2.0", "0.1.15"));
        assert!(!is_newer("v0.1.15", "0.1.15"));
        assert!(!is_newer("0.1.14", "0.1.15"));
    }
}
