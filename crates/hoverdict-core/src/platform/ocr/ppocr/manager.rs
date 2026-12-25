//! ONNX Runtime CPU & PP-OCRv6 model catalog, streaming download manager, and cleanup.

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use crate::core::config::{
    cache_dir, PPOCR_DET_SMALL, PPOCR_DET_TINY, PPOCR_REC_SMALL, PPOCR_REC_TINY,
};
use crate::core::sync::LockExt;

pub const COMP_ORT_RUNTIME: &str = "ort_runtime";
pub const ORT_VERSION: &str = "1.23.2";

#[derive(Debug, Clone)]
pub struct OcrComponentSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub desc: &'static str,
    pub approx_size: &'static str,
    pub hf_repo: Option<&'static str>,
}

pub const OCR_COMPONENT_SPECS: &[OcrComponentSpec] = &[
    OcrComponentSpec {
        id: COMP_ORT_RUNTIME,
        name: "ONNX Runtime CPU 运行库",
        desc: "动态加载 CPU 推理引擎 (v1.23.2)，下载任意模型时自动安装",
        approx_size: "~13 MB",
        hf_repo: None,
    },
    OcrComponentSpec {
        id: PPOCR_DET_TINY,
        name: "PP-OCRv6 Tiny Det",
        desc: "超轻量文本检测模型，CPU 速度最快，适合清晰桌面文字",
        approx_size: "1.7 MB",
        hf_repo: Some("PaddlePaddle/PP-OCRv6_tiny_det_onnx"),
    },
    OcrComponentSpec {
        id: PPOCR_DET_SMALL,
        name: "PP-OCRv6 Small Det",
        desc: "标准文本检测模型，复杂背景与密排小字定位更稳",
        approx_size: "9.4 MB",
        hf_repo: Some("PaddlePaddle/PP-OCRv6_small_det_onnx"),
    },
    OcrComponentSpec {
        id: PPOCR_REC_TINY,
        name: "PP-OCRv6 Tiny Rec",
        desc: "超轻量识别模型（49 语种，含中英，不含日语），响应极快",
        approx_size: "4.3 MB",
        hf_repo: Some("PaddlePaddle/PP-OCRv6_tiny_rec_onnx"),
    },
    OcrComponentSpec {
        id: PPOCR_REC_SMALL,
        name: "PP-OCRv6 Small Rec",
        desc: "标准识别模型（50 语种，含中日英），中文精度更高",
        approx_size: "20.2 MB",
        hf_repo: Some("PaddlePaddle/PP-OCRv6_small_rec_onnx"),
    },
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrComponentStatus {
    pub id: String,
    pub name: String,
    pub desc: String,
    pub approx_size: String,
    pub installed: bool,
    pub size_bytes: u64,
    pub pending_delete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrDownloadState {
    pub busy: bool,
    pub active_id: String,
    pub progress: f32,
    pub status_text: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrStorageStatus {
    pub root_dir: String,
    pub total_bytes: u64,
    pub runtime_installed: bool,
    pub components: Vec<OcrComponentStatus>,
    pub download: OcrDownloadState,
}

static DOWNLOAD_STATE: LazyLock<Mutex<OcrDownloadState>> = LazyLock::new(|| {
    Mutex::new(OcrDownloadState {
        busy: false,
        active_id: String::new(),
        progress: 0.0,
        status_text: String::new(),
        is_error: false,
    })
});

static DOWNLOAD_CANCEL: AtomicBool = AtomicBool::new(false);

pub fn ocr_root_dir() -> PathBuf {
    cache_dir().join("ocr")
}

pub fn runtime_dir() -> PathBuf {
    ocr_root_dir().join("runtime")
}

pub fn models_dir() -> PathBuf {
    ocr_root_dir().join("models")
}

fn pending_delete_marker() -> PathBuf {
    runtime_dir().join(".pending_delete")
}

pub fn runtime_lib_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "onnxruntime.dll"
    }
    #[cfg(target_os = "linux")]
    {
        "libonnxruntime.so"
    }
    #[cfg(target_os = "macos")]
    {
        "libonnxruntime.dylib"
    }
}

pub fn runtime_lib_path() -> PathBuf {
    runtime_dir().join(runtime_lib_filename())
}

pub fn model_dir(model_id: &str) -> PathBuf {
    models_dir().join(model_id)
}

/// Remove ONNX Runtime DLL left behind when user deleted it while loaded on Windows.
/// Must be called early during app startup before any OCR runs.
pub fn cleanup_pending_deletes() {
    let marker = pending_delete_marker();
    if marker.exists() {
        let _ = fs::remove_dir_all(runtime_dir());
    }
}

pub fn is_runtime_pending_delete() -> bool {
    pending_delete_marker().exists()
}

pub fn is_runtime_installed() -> bool {
    if is_runtime_pending_delete() {
        return false;
    }
    let lib = runtime_lib_path();
    let ver = runtime_dir().join("version.txt");
    lib.is_file()
        && fs::metadata(&lib).map(|m| m.len() > 100_000).unwrap_or(false)
        && ver.is_file()
}

pub fn model_paths(model_id: &str) -> Option<(PathBuf, PathBuf)> {
    if !OCR_COMPONENT_SPECS
        .iter()
        .any(|s| s.id == model_id && s.hf_repo.is_some())
    {
        return None;
    }
    let dir = model_dir(model_id);
    let onnx = dir.join("inference.onnx");
    let yml = dir.join("inference.yml");
    if onnx.is_file()
        && yml.is_file()
        && fs::metadata(&onnx).map(|m| m.len() > 50_000).unwrap_or(false)
        && fs::metadata(&yml).map(|m| m.len() > 64).unwrap_or(false)
    {
        Some((onnx, yml))
    } else {
        None
    }
}

pub fn is_model_installed(model_id: &str) -> bool {
    model_paths(model_id).is_some()
}

pub fn is_pair_ready(det_model: &str, rec_model: &str) -> bool {
    is_runtime_installed() && is_model_installed(det_model) && is_model_installed(rec_model)
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
        } else if p.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p));
        }
    }
    total
}

pub fn get_download_state() -> OcrDownloadState {
    DOWNLOAD_STATE.lock_safe().clone()
}

fn set_download_state(busy: bool, active_id: &str, progress: f32, status_text: &str, is_error: bool) {
    let mut g = DOWNLOAD_STATE.lock_safe();
    g.busy = busy;
    g.active_id = active_id.to_string();
    g.progress = progress.clamp(0.0, 1.0);
    g.status_text = status_text.to_string();
    g.is_error = is_error;
}

pub fn cancel_active_download() {
    DOWNLOAD_CANCEL.store(true, Ordering::SeqCst);
}

pub fn get_storage_status() -> OcrStorageStatus {
    let runtime_pending = is_runtime_pending_delete();
    let runtime_ok = is_runtime_installed();
    let mut total_bytes = 0u64;
    let mut components = Vec::with_capacity(OCR_COMPONENT_SPECS.len());

    for spec in OCR_COMPONENT_SPECS {
        let (installed, size_bytes, pending_delete) = if spec.id == COMP_ORT_RUNTIME {
            let sz = if runtime_ok {
                dir_size_bytes(&runtime_dir())
            } else {
                0
            };
            (runtime_ok, sz, runtime_pending)
        } else {
            let ok = is_model_installed(spec.id);
            let sz = if ok {
                dir_size_bytes(&model_dir(spec.id))
            } else {
                0
            };
            (ok, sz, false)
        };
        total_bytes = total_bytes.saturating_add(size_bytes);
        components.push(OcrComponentStatus {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            desc: spec.desc.to_string(),
            approx_size: spec.approx_size.to_string(),
            installed,
            size_bytes,
            pending_delete,
        });
    }

    OcrStorageStatus {
        root_dir: ocr_root_dir().to_string_lossy().to_string(),
        total_bytes,
        runtime_installed: runtime_ok,
        components,
        download: get_download_state(),
    }
}

fn runtime_archive_url() -> Result<&'static str, String> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Ok("https://github.com/microsoft/onnxruntime/releases/download/v1.23.2/onnxruntime-win-x64-1.23.2.zip")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Ok("https://github.com/microsoft/onnxruntime/releases/download/v1.23.2/onnxruntime-linux-x64-1.23.2.tgz")
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok("https://github.com/microsoft/onnxruntime/releases/download/v1.23.2/onnxruntime-osx-arm64-1.23.2.tgz")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Ok("https://github.com/microsoft/onnxruntime/releases/download/v1.23.2/onnxruntime-osx-x86_64-1.23.2.tgz")
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
    )))]
    {
        Err("当前操作系统/架构暂不支持自动下载 ONNX Runtime".into())
    }
}

async fn download_file_streaming(
    http: &reqwest::Client,
    urls: &[String],
    dest_part: &Path,
    active_id: &str,
    label: &str,
    prog_start: f32,
    prog_span: f32,
) -> Result<(), String> {
    if let Some(parent) = dest_part.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
    }
    let mut last_err = String::new();
    for url in urls {
        if DOWNLOAD_CANCEL.load(Ordering::SeqCst) {
            let _ = fs::remove_file(dest_part);
            return Err("已取消下载".into());
        }
        let resp = match http
            .get(url)
            .timeout(Duration::from_secs(300))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                last_err = format!("HTTP {} ({url})", r.status());
                continue;
            }
            Err(e) => {
                last_err = format!("{e}");
                continue;
            }
        };

        let total = resp.content_length().unwrap_or(0);
        let mut file =
            fs::File::create(dest_part).map_err(|e| format!("创建临时文件失败: {e}"))?;
        let mut downloaded = 0u64;
        let mut stream = resp.bytes_stream();
        let mut failed = None;

        while let Some(chunk_res) = stream.next().await {
            if DOWNLOAD_CANCEL.load(Ordering::SeqCst) {
                failed = Some("已取消下载".to_string());
                break;
            }
            match chunk_res {
                Ok(bytes) => {
                    if let Err(e) = file.write_all(&bytes) {
                        failed = Some(format!("写入文件失败: {e}"));
                        break;
                    }
                    downloaded = downloaded.saturating_add(bytes.len() as u64);
                    let frac = if total > 0 {
                        (downloaded as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        0.5
                    };
                    let mb_done = downloaded as f64 / (1024.0 * 1024.0);
                    let text = if total > 0 {
                        let mb_tot = total as f64 / (1024.0 * 1024.0);
                        format!("正在下载 {label}… {mb_done:.1} / {mb_tot:.1} MB")
                    } else {
                        format!("正在下载 {label}… {mb_done:.1} MB")
                    };
                    set_download_state(true, active_id, prog_start + prog_span * frac, &text, false);
                }
                Err(e) => {
                    failed = Some(format!("网络中断: {e}"));
                    break;
                }
            }
        }
        drop(file);

        if let Some(err) = failed {
            let _ = fs::remove_file(dest_part);
            if err == "已取消下载" {
                return Err(err);
            }
            last_err = err;
            continue;
        }
        if downloaded < 64 {
            let _ = fs::remove_file(dest_part);
            last_err = "下载文件异常为空".into();
            continue;
        }
        return Ok(());
    }
    Err(if last_err.is_empty() {
        format!("下载 {label} 失败")
    } else {
        format!("下载 {label} 失败: {last_err}")
    })
}

#[cfg(target_os = "windows")]
fn extract_runtime_archive(archive_path: &Path, dest_lib: &Path) -> Result<(), String> {
    let f = fs::File::open(archive_path).map_err(|e| format!("打开压缩包失败: {e}"))?;
    let mut zip = zip::ZipArchive::new(f).map_err(|e| format!("解析 ZIP 失败: {e}"))?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("读取 ZIP 条目失败: {e}"))?;
        let name = entry.name().replace('\\', "/");
        if name.ends_with("/lib/onnxruntime.dll") || name == "onnxruntime.dll" {
            let tmp = dest_lib.with_extension("dll.part");
            let mut out =
                fs::File::create(&tmp).map_err(|e| format!("创建 DLL 临时文件失败: {e}"))?;
            std::io::copy(&mut entry, &mut out).map_err(|e| format!("解压 DLL 失败: {e}"))?;
            drop(out);
            let _ = fs::remove_file(dest_lib);
            fs::rename(&tmp, dest_lib).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                format!("保存 onnxruntime.dll 失败: {e}")
            })?;
            return Ok(());
        }
    }
    Err("压缩包中未找到 onnxruntime.dll".into())
}

#[cfg(unix)]
fn extract_runtime_archive(archive_path: &Path, dest_lib: &Path) -> Result<(), String> {
    let f = fs::File::open(archive_path).map_err(|e| format!("打开压缩包失败: {e}"))?;
    let gz = flate2::read::GzDecoder::new(f);
    let mut archive = tar::Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| format!("解析 tar.gz 失败: {e}"))?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("读取 tar 条目失败: {e}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path_str = entry
            .path()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let is_target = {
            #[cfg(target_os = "linux")]
            {
                path_str.contains("/lib/libonnxruntime.so.")
                    && !path_str.ends_with(".a")
                    && !path_str.contains("providers")
            }
            #[cfg(target_os = "macos")]
            {
                path_str.contains("/lib/libonnxruntime.")
                    && path_str.ends_with(".dylib")
            }
        };
        if is_target {
            let tmp = dest_lib.with_extension("part");
            let mut out =
                fs::File::create(&tmp).map_err(|e| format!("创建动态库临时文件失败: {e}"))?;
            std::io::copy(&mut entry, &mut out).map_err(|e| format!("解压动态库失败: {e}"))?;
            drop(out);
            let _ = fs::remove_file(dest_lib);
            fs::rename(&tmp, dest_lib).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                format!("保存动态库失败: {e}")
            })?;
            return Ok(());
        }
    }
    Err("压缩包中未找到 ONNX Runtime 动态库".into())
}

async fn install_runtime(
    http: &reqwest::Client,
    active_id: &str,
    prog_start: f32,
    prog_span: f32,
) -> Result<(), String> {
    if is_runtime_installed() {
        return Ok(());
    }
    let url = runtime_archive_url()?.to_string();
    let rdir = runtime_dir();
    fs::create_dir_all(&rdir).map_err(|e| format!("创建运行库目录失败: {e}"))?;
    let _ = fs::remove_file(pending_delete_marker());

    let archive_part = rdir.join("ort_download.part");
    download_file_streaming(
        http,
        &[url],
        &archive_part,
        active_id,
        "ONNX Runtime CPU",
        prog_start,
        prog_span * 0.85,
    )
    .await?;

    set_download_state(
        true,
        active_id,
        prog_start + prog_span * 0.9,
        "正在解压 ONNX Runtime 运行库…",
        false,
    );
    let dest_lib = runtime_lib_path();
    let archive_clone = archive_part.clone();
    let dest_clone = dest_lib.clone();
    let extract_res = tokio::task::spawn_blocking(move || {
        let r = extract_runtime_archive(&archive_clone, &dest_clone);
        let _ = fs::remove_file(&archive_clone);
        r
    })
    .await
    .map_err(|e| format!("解压线程异常: {e}"))?;
    extract_res?;

    fs::write(rdir.join("version.txt"), ORT_VERSION)
        .map_err(|e| format!("写入运行库版本信息失败: {e}"))?;
    Ok(())
}

fn mirror_hosts(mirror: &str) -> [&'static str; 2] {
    if mirror == "huggingface" {
        ["huggingface.co", "hf-mirror.com"]
    } else {
        ["hf-mirror.com", "huggingface.co"]
    }
}

async fn install_model(
    http: &reqwest::Client,
    spec: &OcrComponentSpec,
    mirror: &str,
    prog_start: f32,
    prog_span: f32,
) -> Result<(), String> {
    let repo = spec
        .hf_repo
        .ok_or_else(|| format!("组件 {} 不是可下载模型", spec.id))?;
    let dir = model_dir(spec.id);
    fs::create_dir_all(&dir).map_err(|e| format!("创建模型目录失败: {e}"))?;
    let hosts = mirror_hosts(mirror);

    // 1. Download inference.yml (config + dictionary)
    let yml_urls: Vec<String> = hosts
        .iter()
        .map(|h| format!("https://{h}/{repo}/resolve/main/inference.yml"))
        .collect();
    let yml_part = dir.join("inference.yml.part");
    let yml_dest = dir.join("inference.yml");
    download_file_streaming(
        http,
        &yml_urls,
        &yml_part,
        spec.id,
        &format!("{} 配置", spec.name),
        prog_start,
        prog_span * 0.12,
    )
    .await?;
    let _ = fs::remove_file(&yml_dest);
    fs::rename(&yml_part, &yml_dest).map_err(|e| {
        let _ = fs::remove_file(&yml_part);
        format!("保存 inference.yml 失败: {e}")
    })?;

    // 2. Download inference.onnx
    let onnx_urls: Vec<String> = hosts
        .iter()
        .map(|h| format!("https://{h}/{repo}/resolve/main/inference.onnx"))
        .collect();
    let onnx_part = dir.join("inference.onnx.part");
    let onnx_dest = dir.join("inference.onnx");
    download_file_streaming(
        http,
        &onnx_urls,
        &onnx_part,
        spec.id,
        spec.name,
        prog_start + prog_span * 0.12,
        prog_span * 0.88,
    )
    .await?;
    let _ = fs::remove_file(&onnx_dest);
    fs::rename(&onnx_part, &onnx_dest).map_err(|e| {
        let _ = fs::remove_file(&onnx_part);
        format!("保存 inference.onnx 失败: {e}")
    })?;
    Ok(())
}

/// Download a component (either `ort_runtime` or a PP-OCRv6 model).
/// When downloading a model and `ort_runtime` is not yet installed, automatically installs
/// `ort_runtime` first so the user can get running in one click.
pub async fn download_component(
    http: &reqwest::Client,
    component_id: &str,
    mirror: &str,
) -> Result<String, String> {
    let spec = OCR_COMPONENT_SPECS
        .iter()
        .find(|s| s.id == component_id)
        .ok_or_else(|| format!("未知 OCR 组件: {component_id}"))?;

    {
        let mut g = DOWNLOAD_STATE.lock_safe();
        if g.busy {
            return Err("已有正在进行的 OCR 下载任务，请稍候或先取消".into());
        }
        g.busy = true;
        g.active_id = component_id.to_string();
        g.progress = 0.0;
        g.status_text = format!("准备下载 {}…", spec.name);
        g.is_error = false;
    }
    DOWNLOAD_CANCEL.store(false, Ordering::SeqCst);

    let res = if component_id == COMP_ORT_RUNTIME {
        install_runtime(http, component_id, 0.0, 1.0)
            .await
            .map(|_| "✓ ONNX Runtime CPU 运行库已就绪".to_string())
    } else {
        let need_rt = !is_runtime_installed();
        if need_rt {
            if let Err(e) = install_runtime(http, component_id, 0.0, 0.55).await {
                Err(e)
            } else {
                install_model(http, spec, mirror, 0.55, 0.45)
                    .await
                    .map(|_| format!("✓ 已安装运行库与 {}", spec.name))
            }
        } else {
            install_model(http, spec, mirror, 0.0, 1.0)
                .await
                .map(|_| format!("✓ {} 已下载就绪", spec.name))
        }
    };

    match &res {
        Ok(msg) => set_download_state(false, "", 1.0, msg, false),
        Err(err) => set_download_state(false, "", 0.0, err, true),
    }
    res
}

/// Delete a single component (unloads active ONNX sessions first).
pub fn delete_component(component_id: &str) -> Result<String, String> {
    if get_download_state().busy {
        return Err("请先等待或取消当前下载任务".into());
    }
    super::runtime::unload_all_sessions();
    if component_id == COMP_ORT_RUNTIME {
        return delete_runtime_dir();
    }
    let dir = model_dir(component_id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("删除模型失败: {e}"))?;
    }
    Ok("已删除模型并释放内存".into())
}

fn delete_runtime_dir() -> Result<String, String> {
    let rdir = runtime_dir();
    if !rdir.exists() {
        return Ok("运行库已清理".into());
    }
    let _ = fs::remove_file(rdir.join("version.txt"));
    match fs::remove_dir_all(&rdir) {
        Ok(()) => Ok("已删除 ONNX Runtime 运行库".into()),
        Err(_) => {
            // On Windows, a previously LoadLibrary'd DLL remains locked until process exit.
            // Mark it pending deletion so the app immediately treats it as uninstalled and
            // removes the file cleanly on the very next startup before loading anything.
            let _ = fs::create_dir_all(&rdir);
            let _ = fs::write(pending_delete_marker(), b"1");
            Ok("已停用 ONNX Runtime，运行库文件将在下次重启软件时自动移除".into())
        }
    }
}

/// One-click delete for all downloaded PP-OCRv6 models and the ONNX Runtime library.
pub fn delete_all_ppocr() -> Result<String, String> {
    if get_download_state().busy {
        return Err("请先等待或取消当前下载任务".into());
    }
    super::runtime::unload_all_sessions();
    let mdir = models_dir();
    if mdir.exists() {
        fs::remove_dir_all(&mdir).map_err(|e| format!("清理模型目录失败: {e}"))?;
    }
    let rt_msg = delete_runtime_dir()?;
    if is_runtime_pending_delete() {
        Ok(format!("已删除全部 PP-OCRv6 模型；{rt_msg}"))
    } else {
        let _ = fs::remove_dir_all(ocr_root_dir());
        Ok("已一键清空 ONNX Runtime 运行库与全部 PP-OCRv6 模型".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_cover_runtime_and_all_four_models() {
        let ids: Vec<&str> = OCR_COMPONENT_SPECS.iter().map(|s| s.id).collect();
        assert!(ids.contains(&COMP_ORT_RUNTIME));
        assert!(ids.contains(&PPOCR_DET_TINY));
        assert!(ids.contains(&PPOCR_DET_SMALL));
        assert!(ids.contains(&PPOCR_REC_TINY));
        assert!(ids.contains(&PPOCR_REC_SMALL));
    }

    #[test]
    fn mirror_host_order_respects_preference() {
        assert_eq!(mirror_hosts("hf_mirror"), ["hf-mirror.com", "huggingface.co"]);
        assert_eq!(mirror_hosts("huggingface"), ["huggingface.co", "hf-mirror.com"]);
    }
}
