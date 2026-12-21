mod install;
mod verify;

use serde::{Deserialize, Serialize};
use std::time::Duration;

use install::{expected_asset_name, extract_archive, stage_and_schedule_replace};
use verify::{
    extract_tag_from_release_url, find_expected_sha256, is_allowed_update_url, is_newer,
    is_same_version, parse_iso8601_utc, sha256_hex, short_sha, verify_minisign,
};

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
    pub sha256_sig_url: Option<String>,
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
        mk_asset("SHA256SUMS.txt.minisig"),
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
            sha256_sig_url: None,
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
    let sha256_sig_url = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt.minisig"))
        .map(|a| a.browser_download_url.clone());

    let mut rebuild_reason: Option<String> = None;
    if !version_newer && version_same {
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
                                    // Only offer same-version rebuild when the remote asset is actually
                                    // newer than this binary; never downgrade experimental/newer builds.
                                    let local_epoch = BUILD_EPOCH.trim().parse::<u64>().unwrap_or(0);
                                    let remote_newer = match (
                                        local_epoch,
                                        parse_iso8601_utc(&asset.updated_at),
                                    ) {
                                        (0, _) => true,
                                        (le, Some(re)) => re > le.saturating_add(900),
                                        (_, None) => false,
                                    };
                                    if remote_newer {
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
                sha256_sig_url: None,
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
        sha256_sig_url,
        message,
    })
}

/// Step 2: Download, verify SHA-256 (fail-closed), extract, replace executable, and schedule relaunch.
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

    // Fail-closed cryptographic verification:
    // 1. Download SHA256SUMS.txt and its minisign signature SHA256SUMS.txt.minisig.
    // 2. Verify SHA256SUMS.txt against the compiled-in Ed25519 public key.
    // 3. Verify the downloaded archive matches the signed SHA-256 digest.
    let sum_url = info
        .sha256_url
        .as_deref()
        .filter(|u| is_allowed_update_url(u))
        .ok_or_else(|| "未找到可信的 SHA256SUMS.txt 校验文件，已中止安装".to_string())?;
    let sig_url = info
        .sha256_sig_url
        .as_deref()
        .filter(|u| is_allowed_update_url(u))
        .ok_or_else(|| "未找到可信的发布签名文件 (SHA256SUMS.txt.minisig)，已中止安装".to_string())?;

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
    let sum_bytes = sum_resp
        .bytes()
        .await
        .map_err(|e| format!("读取校验文件失败: {e}"))?;

    let sig_resp = http
        .get(sig_url)
        .header("User-Agent", format!("HoverDict/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("下载发布签名文件失败: {e}"))?;
    if !sig_resp.status().is_success() {
        return Err(format!(
            "下载发布签名文件失败 (HTTP {})，已中止安装",
            sig_resp.status().as_u16()
        ));
    }
    let sig_text = sig_resp
        .text()
        .await
        .map_err(|e| format!("读取发布签名文件失败: {e}"))?;

    verify_minisign(&sum_bytes, &sig_text).map_err(|e| {
        crate::core::log::warn("updater", &format!("minisign verification failed: {e}"));
        format!("{e}，已中止安装")
    })?;
    crate::core::log::info("updater", "minisign signature verified");

    let sum_text = std::str::from_utf8(&sum_bytes)
        .map_err(|_| "校验文件不是有效的 UTF-8 文本，已中止安装".to_string())?;
    let expected = find_expected_sha256(sum_text, &info.asset_name)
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

    let tmp_dir =
        std::env::temp_dir().join(format!("hd_update_{}", uuid::Uuid::new_v4().simple()));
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
