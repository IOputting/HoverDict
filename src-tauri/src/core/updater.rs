use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BUILD_COMMIT: &str = env!("HOVERDICT_BUILD_COMMIT");
pub const BUILD_EPOCH: &str = env!("HOVERDICT_BUILD_EPOCH");
const RELEASE_API_URL: &str = "https://api.github.com/repos/IOputting/HoverDict/releases/latest";
const RELEASE_WEB_LATEST_URL: &str = "https://github.com/IOputting/HoverDict/releases/latest";
const RELEASE_DOWNLOAD_BASE: &str = "https://github.com/IOputting/HoverDict/releases/download";

#[derive(Serialize, Clone, Debug)]
pub struct CheckUpdateResult {
    pub has_update: bool,
    pub current_version: String,
    pub latest_version: String,
    pub download_url: String,
    pub asset_name: String,
    pub sha256_url: Option<String>,
    pub message: String,
}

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
    #[serde(default)]
    updated_at: String,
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

pub fn is_same_version(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l == c,
        _ => false,
    }
}

/// Parse an RFC 3339 / ISO-8601 UTC timestamp like `2026-12-06T13:16:35Z` into Unix seconds.
pub fn parse_iso8601_utc(s: &str) -> Option<u64> {
    let clean = s.trim().strip_suffix('Z')?;
    let (date, time) = clean.split_once('T')?;
    let mut dp = date.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: i64 = dp.next()?.parse().ok()?;
    let day: i64 = dp.next()?.parse().ok()?;
    let mut tp = time.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let min: i64 = tp.next()?.parse().ok()?;
    let sec: i64 = tp.next()?.split('.').next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Howard Hinnant's civil_from_days inverse (days since 1970-01-01)
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hour * 3600 + min * 60 + sec;
    u64::try_from(secs).ok()
}

fn short_sha(s: &str) -> &str {
    let t = s.trim();
    &t[..t.len().min(7)]
}

/// Pure-Rust SHA-256 (FIPS 180-4) so release archives can be verified with zero extra crates.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

fn find_expected_sha256(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(file) = parts.next() else { continue };
        let clean_file = file.trim_start_matches('*');
        let base = clean_file.rsplit(['/', '\\']).next().unwrap_or(clean_file);
        if base == asset_name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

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
        // Use .NET ZipFile directly instead of Expand-Archive so mixed PS 5.1 / PS 7
        // PSModulePath environments never fail with ExtractToDirectory overload errors.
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

fn stage_and_schedule_replace(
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
        // On Unix, `rename` atomically replaces the target path in the same directory
        // without deleting the old executable first (no half-deleted brick state).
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
        // Write UTF-8 with BOM so Windows PowerShell 5.1 parses non-ASCII paths cleanly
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

fn extract_tag_from_release_url(url: &str) -> Option<String> {
    let idx = url.find("/releases/tag/")?;
    let rest = &url[idx + "/releases/tag/".len()..];
    let tag = rest.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

/// Fallback when `api.github.com` returns 403/429 (unauthenticated IP rate limit, common on
/// shared proxies/VPNs): follow `github.com/.../releases/latest` redirect (no API rate limit)
/// and derive deterministic release asset URLs from the resolved tag.
async fn fetch_release_via_web_redirect(
    http: &reqwest::Client,
    asset_name: &str,
) -> Result<GhRelease, String> {
    let resp = http
        .get(RELEASE_WEB_LATEST_URL)
        .header("User-Agent", format!("HoverDict/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("请求 GitHub Releases 页面失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("检查更新失败 (HTTP {})", resp.status().as_u16()));
    }
    let final_url = resp.url().as_str().to_string();
    let tag = extract_tag_from_release_url(&final_url)
        .ok_or_else(|| "无法从 GitHub Releases 页面解析最新版本号".to_string())?;
    let mk_asset = |name: &str| GhAsset {
        name: name.to_string(),
        browser_download_url: format!("{RELEASE_DOWNLOAD_BASE}/{tag}/{name}"),
        updated_at: String::new(),
    };
    let assets = vec![
        mk_asset(asset_name),
        mk_asset("SHA256SUMS.txt"),
        mk_asset("BUILD_COMMIT.txt"),
    ];
    Ok(GhRelease {
        tag_name: tag,
        assets,
    })
}

/// Step 1: Check GitHub Releases without downloading the binary yet.
pub async fn check_for_update(http: &reqwest::Client) -> Result<CheckUpdateResult, String> {
    let asset_name = expected_asset_name()
        .ok_or_else(|| "当前系统架构暂不支持自动更新，请前往 Releases 页面手动下载".to_string())?;

    let api_res = http
        .get(RELEASE_API_URL)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", format!("HoverDict/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await;

    let release: GhRelease = match api_res {
        Ok(resp) if resp.status().is_success() => resp
            .json()
            .await
            .map_err(|e| format!("解析 Release 信息失败: {e}"))?,
        Ok(resp) => {
            let status = resp.status().as_u16();
            crate::core::log::warn(
                "updater",
                &format!("GitHub API returned HTTP {status}, falling back to web redirect"),
            );
            fetch_release_via_web_redirect(http, asset_name)
                .await
                .map_err(|_| format!("检查更新失败 (HTTP {status})"))?
        }
        Err(api_err) => {
            crate::core::log::warn(
                "updater",
                &format!("GitHub API request failed ({api_err}), falling back to web redirect"),
            );
            fetch_release_via_web_redirect(http, asset_name)
                .await
                .map_err(|_| format!("请求 GitHub Releases 失败: {api_err}"))?
        }
    };

    let latest_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();

    let version_newer = is_newer(&latest_version, CURRENT_VERSION);
    let version_same = is_same_version(&latest_version, CURRENT_VERSION);

    if !version_newer && !version_same {
        return Ok(CheckUpdateResult {
            has_update: false,
            current_version: CURRENT_VERSION.into(),
            latest_version,
            download_url: String::new(),
            asset_name: asset_name.into(),
            sha256_url: None,
            message: format!("当前已是最新版本 (v{CURRENT_VERSION})"),
        });
    }

    let asset = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .ok_or_else(|| format!("v{latest_version} 发布中未找到适配包 {asset_name}"))?;

    let sha256_url = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.browser_download_url.clone());

    let mut rebuild_reason: Option<String> = None;
    if !version_newer && version_same {
        // Same version tag (e.g. tag re-pushed/rebuilt): first check exact commit SHA from
        // BUILD_COMMIT.txt; if unavailable (older releases), fall back to asset updated_at vs
        // compile-time BUILD_EPOCH with a 15-minute CI upload grace window.
        let mut commit_checked = false;
        if !BUILD_COMMIT.trim().is_empty() {
            if let Some(commit_asset) = release
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("BUILD_COMMIT.txt"))
            {
                if let Ok(cresp) = http
                    .get(&commit_asset.browser_download_url)
                    .header("User-Agent", format!("HoverDict/{CURRENT_VERSION}"))
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await
                {
                    if cresp.status().is_success() {
                        if let Ok(remote_commit) = cresp.text().await {
                            let rc = remote_commit.trim();
                            let lc = BUILD_COMMIT.trim();
                            if rc.len() >= 7 && rc.chars().all(|c| c.is_ascii_hexdigit()) {
                                commit_checked = true;
                                if !rc.eq_ignore_ascii_case(lc) {
                                    rebuild_reason = Some(format!(
                                        "发现 v{latest_version} 的新构建（{} → {}）",
                                        short_sha(lc),
                                        short_sha(rc)
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }

        if !commit_checked {
            let local_epoch = BUILD_EPOCH.trim().parse::<u64>().unwrap_or(0);
            if local_epoch > 0 {
                if let Some(remote_epoch) = parse_iso8601_utc(&asset.updated_at) {
                    if remote_epoch > local_epoch.saturating_add(900) {
                        rebuild_reason = Some(format!(
                            "发现 v{latest_version} 的重新构建版本（{}）",
                            asset.updated_at
                        ));
                    }
                }
            }
        }

        if rebuild_reason.is_none() {
            let local_short = short_sha(BUILD_COMMIT);
            let ver_label = if local_short.is_empty() {
                format!("v{CURRENT_VERSION}")
            } else {
                format!("v{CURRENT_VERSION} ({local_short})")
            };
            return Ok(CheckUpdateResult {
                has_update: false,
                current_version: CURRENT_VERSION.into(),
                latest_version,
                download_url: String::new(),
                asset_name: asset_name.into(),
                sha256_url: None,
                message: format!("当前已是最新版本 ({ver_label})"),
            });
        }
    }

    let message = rebuild_reason
        .unwrap_or_else(|| format!("发现新版本 v{latest_version}（当前 v{CURRENT_VERSION}）"));

    crate::core::log::info(
        "updater",
        &format!("found update v{latest_version} asset={asset_name} msg={message}"),
    );

    Ok(CheckUpdateResult {
        has_update: true,
        current_version: CURRENT_VERSION.into(),
        latest_version: latest_version.clone(),
        download_url: asset.browser_download_url.clone(),
        asset_name: asset_name.into(),
        sha256_url,
        message,
    })
}

/// Step 2: Download, verify SHA-256 (fail-closed), extract, replace executable, and schedule relaunch.
fn is_allowed_update_url(u: &str) -> bool {
    url::Url::parse(u)
        .ok()
        .map(|p| {
            p.scheme() == "https"
                && matches!(
                    p.host_str(),
                    Some(
                        "github.com"
                            | "objects.githubusercontent.com"
                            | "release-assets.githubusercontent.com"
                    )
                )
        })
        .unwrap_or(false)
}

pub async fn download_and_apply_update(
    http: &reqwest::Client,
    open_settings_after: bool,
) -> Result<UpdateStatus, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
    if UPDATE_IN_PROGRESS
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("更新正在进行中，请稍候".into());
    }
    struct UpdateGuard;
    impl Drop for UpdateGuard {
        fn drop(&mut self) {
            UPDATE_IN_PROGRESS.store(false, Ordering::SeqCst);
        }
    }
    let _guard = UpdateGuard;

    let info = check_for_update(http).await?;
    if !info.has_update {
        return Ok(UpdateStatus {
            status: "up_to_date".into(),
            current_version: info.current_version,
            latest_version: info.latest_version,
            message: info.message,
        });
    }

    if !is_allowed_update_url(&info.download_url) {
        return Err("更新包下载地址不受信任，已中止安装".into());
    }

    let dl_resp = http
        .get(&info.download_url)
        .header("User-Agent", format!("HoverDict/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(180))
        .send()
        .await
        .map_err(|e| format!("下载 v{} 失败: {e}", info.latest_version))?;

    if !dl_resp.status().is_success() {
        return Err(format!(
            "下载 v{} 失败 (HTTP {})",
            info.latest_version,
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

    // Fail-closed SHA-256 verification: require SHA256SUMS.txt and a matching hash before installing.
    let sum_url = info
        .sha256_url
        .as_deref()
        .filter(|u| is_allowed_update_url(u))
        .ok_or_else(|| "未找到可信的 SHA256SUMS.txt 校验文件，已中止安装".to_string())?;
    let sum_resp = http
        .get(sum_url)
        .header("User-Agent", format!("HoverDict/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("下载校验文件 SHA256SUMS.txt 失败: {e}"))?;
    if !sum_resp.status().is_success() {
        return Err(format!(
            "下载校验文件失败 (HTTP {})，已中止安装",
            sum_resp.status().as_u16()
        ));
    }
    let sum_text = sum_resp
        .text()
        .await
        .map_err(|e| format!("读取校验文件失败: {e}"))?;
    let expected = find_expected_sha256(&sum_text, &info.asset_name)
        .ok_or_else(|| format!("校验文件中未找到 {} 的摘要，已中止安装", info.asset_name))?;
    let actual = sha256_hex(&bytes);
    if actual != expected {
        crate::core::log::warn(
            "updater",
            &format!("sha256 mismatch: expected={expected} actual={actual}"),
        );
        return Err("更新包 SHA-256 校验失败，已中止安装".into());
    }
    crate::core::log::info("updater", &format!("sha256 verified: {actual}"));

    let tmp_dir = std::env::temp_dir().join(format!("hd_update_{}", uuid::Uuid::new_v4().simple()));
    let archive_path = tmp_dir.join(&info.asset_name);
    let extract_dir = tmp_dir.join("extracted");

    let tmp_dir_c = tmp_dir.clone();
    let new_ver = info.latest_version.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        std::fs::create_dir_all(&tmp_dir_c)
            .map_err(|e| format!("创建临时目录失败: {e}"))?;
        std::fs::write(&archive_path, &bytes)
            .map_err(|e| format!("写入临时更新包失败: {e}"))?;
        let extracted_bin = extract_archive(&archive_path, &extract_dir)?;
        stage_and_schedule_replace(&extracted_bin, &tmp_dir_c, &new_ver, open_settings_after)
    })
    .await
    .map_err(|e| format!("更新任务异常: {e}"))?;

    if let Err(e) = res {
        crate::core::log::warn("updater", &format!("apply failed: {e}"));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }

    crate::core::log::info(
        "updater",
        &format!("staged v{} and scheduled relaunch", info.latest_version),
    );

    Ok(UpdateStatus {
        status: "updating".into(),
        current_version: info.current_version,
        latest_version: info.latest_version.clone(),
        message: format!("已下载 v{}，正在替换并重启应用…", info.latest_version),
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
        assert!(is_same_version("v0.1.15", "0.1.15"));
        assert!(!is_newer("0.1.14", "0.1.15"));
    }

    #[test]
    fn test_parse_iso8601_utc() {
        assert_eq!(parse_iso8601_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_utc("2026-12-06T13:16:35Z"), Some(1796562995));
        assert_eq!(parse_iso8601_utc("invalid"), None);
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
    fn test_sha256_nist_vectors_and_sums_parse() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  HoverDict-windows-x86_64.zip\n";
        assert_eq!(
            find_expected_sha256(sums, "HoverDict-windows-x86_64.zip").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn test_extract_tag_from_release_url() {
        assert_eq!(
            extract_tag_from_release_url("https://github.com/IOputting/HoverDict/releases/tag/v0.1.34").as_deref(),
            Some("v0.1.34")
        );
        assert_eq!(
            extract_tag_from_release_url("https://github.com/IOputting/HoverDict/releases/tag/v0.2.0?foo=1").as_deref(),
            Some("v0.2.0")
        );
        assert_eq!(
            extract_tag_from_release_url("https://github.com/IOputting/HoverDict/releases"),
            None
        );
    }

    #[test]
    fn test_allowed_update_url_and_sha256_variants() {
        assert!(is_allowed_update_url(
            "https://github.com/IOputting/HoverDict/releases/download/v0.1.49/HoverDict-linux-x86_64.tar.gz"
        ));
        assert!(is_allowed_update_url(
            "https://objects.githubusercontent.com/github-production-release-asset-123"
        ));
        assert!(is_allowed_update_url(
            "https://release-assets.githubusercontent.com/some-asset"
        ));
        assert!(!is_allowed_update_url(
            "http://github.com/IOputting/HoverDict/releases/download/v0.1.49/a.tar.gz"
        ));
        assert!(!is_allowed_update_url(
            "https://github.com.evil.example/HoverDict.tar.gz"
        ));
        assert!(!is_allowed_update_url("file:///tmp/hoverdict"));

        let sums = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD *dist/HoverDict-macos-arm64.tar.gz\n";
        assert_eq!(
            find_expected_sha256(sums, "HoverDict-macos-arm64.tar.gz").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(find_expected_sha256(sums, "nonexistent.tar.gz"), None);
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

        // 1. Valid archive (>= 100KB binary)
        let ok_arc = make_archive("valid", Some(128 * 1024));
        let extracted = extract_archive(&ok_arc, &root.join("out_valid")).expect("valid extract");
        assert!(extracted.is_file());
        assert_eq!(std::fs::metadata(&extracted).unwrap().len(), 128 * 1024);

        // 2. Undersized binary (< 100KB) must fail
        let small_arc = make_archive("small", Some(1024));
        assert!(extract_archive(&small_arc, &root.join("out_small")).is_err());

        // 3. Missing binary must fail
        let missing_arc = make_archive("missing", None);
        assert!(extract_archive(&missing_arc, &root.join("out_missing")).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
