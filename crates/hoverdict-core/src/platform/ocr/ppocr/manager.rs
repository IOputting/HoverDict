//! ONNX Runtime CPU & PP-OCRv6 model catalog, concurrent streaming download manager, and cleanup.

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use crate::core::config::{
    cache_dir, PPOCR_DET_SMALL, PPOCR_DET_TINY, PPOCR_REC_SMALL, PPOCR_REC_TINY,
};
use crate::core::sync::LockExt;

pub const COMP_ORT_RUNTIME: &str = "ort_runtime";
pub const COMP_MFD: &str = "pix2text_mfd_20240618";
pub(super) const MFD_FILE: &str = "mfd-v20240618.onnx";
const MFD_SIZE: u64 = 44_573_224;
const MFD_REV: &str = "fc3797af79391c32ed0d56f8b5f437b5a49271be";
const MFD_SHA: &str = "51a8854743b17ae654729af8db82a630c1ccfa06debf4856c8b28055f87d02c1";

pub(super) fn verify_mfd(path: &Path) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|_| "请先下载 Pix2Text-MFD")?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    let mut total = 0;
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MFD_SIZE {
            break;
        }
        hash.update(&buf[..n]);
    }
    use std::fmt::Write as _;
    let mut digest = String::with_capacity(64);
    for byte in hash.finalize().as_slice() {
        let _ = write!(&mut digest, "{byte:02x}");
    }
    if total != MFD_SIZE || digest != MFD_SHA {
        return Err("公式模型校验失败，请删除后重新下载 Pix2Text-MFD".into());
    }
    Ok(())
}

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
    OcrComponentSpec {
        id: COMP_MFD,
        name: "Pix2Text-MFD",
        desc: "截图公式区域检测，支持系统 OCR 和 PP-OCR，不识别 LaTeX",
        approx_size: "44.6 MB",
        hf_repo: Some("breezedeus/pix2text-mfd"),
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
    pub downloading: bool,
    pub download_progress: f32,
    pub download_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrStorageStatus {
    pub root_dir: String,
    pub total_bytes: u64,
    pub runtime_installed: bool,
    pub any_downloading: bool,
    pub components: Vec<OcrComponentStatus>,
}

struct ActiveDownload {
    progress: f32,
    status_text: String,
    cancel: Arc<AtomicBool>,
}

static ACTIVE_DOWNLOADS: LazyLock<Mutex<HashMap<String, ActiveDownload>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Serializes one-time ONNX Runtime archive installation so clicking multiple models
/// concurrently never double-downloads the runtime while still downloading all models in parallel.
static RUNTIME_INSTALL_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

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

// A second session can share this cache even with a different IPC endpoint.
// Hold the lease for the lifetime of the process, including blocking downloads.
static MODEL_OWNER: std::sync::OnceLock<fs::File> = std::sync::OnceLock::new();

pub fn cleanup_pending_deletes() {
    let claim = || -> std::io::Result<fs::File> {
        fs::create_dir_all(ocr_root_dir())?;
        let file = fs::OpenOptions::new().create(true).truncate(false).write(true)
            .read(true).open(ocr_root_dir().join(".owner.lock"))?;
        file.try_lock()?;
        Ok(file)
    };
    let Ok(lease) = claim() else {
        crate::core::log::warn("ocr", "OCR 缓存不可写或被另一实例占用，跳过清理");
        return;
    };
    let marker = pending_delete_marker();
    if marker.exists() {
        let _ = fs::remove_dir_all(runtime_dir());
    }
    recover_model_dirs(&models_dir());
    let _ = MODEL_OWNER.set(lease);
}

fn recover_model_dirs(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) { continue }
        let Ok(name) = entry.file_name().into_string() else { continue };
        for spec in OCR_COMPONENT_SPECS.iter().filter(|s| s.hf_repo.is_some()) {
            let Some(suffix) = name.strip_prefix(spec.id) else { continue };
            if suffix == ".bak" {
                let target = root.join(spec.id);
                // If the live path cannot be inspected, preserve the backup.
                match fs::symlink_metadata(&target) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let _ = fs::rename(entry.path(), target);
                    }
                    Ok(m) if m.file_type().is_dir() => { let _ = fs::remove_dir_all(entry.path()); }
                    _ => {}
                }
            } else if let Some(id) = suffix.strip_prefix(".staging.") {
                if id.len() == 32 && uuid::Uuid::parse_str(id).is_ok_and(|u| u.get_version_num() == 4) {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
    }
}

fn require_model_owner() -> Result<(), String> {
    MODEL_OWNER.get().map(|_| ()).ok_or_else(|| "OCR 缓存未就绪或被占用，请关掉其他实例并重启".into())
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
    if model_id == COMP_MFD {
        return fs::metadata(model_dir(model_id).join(MFD_FILE))
            .is_ok_and(|m| m.is_file() && m.len() == MFD_SIZE);
    }
    model_paths(model_id).is_some()
}

pub fn is_pair_ready(det_model: &str, rec_model: &str) -> bool {
    is_runtime_installed() && model_paths(det_model).is_some() && model_paths(rec_model).is_some()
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

fn update_component_progress(component_id: &str, progress: f32, status_text: &str) {
    let mut g = ACTIVE_DOWNLOADS.lock_safe();
    if let Some(entry) = g.get_mut(component_id) {
        entry.progress = progress.clamp(0.0, 1.0);
        entry.status_text = status_text.to_string();
    }
}

pub fn has_active_downloads() -> bool {
    !ACTIVE_DOWNLOADS.lock_safe().is_empty()
}

pub fn cancel_component_download(component_id: &str) {
    let g = ACTIVE_DOWNLOADS.lock_safe();
    if let Some(entry) = g.get(component_id) {
        entry.cancel.store(true, Ordering::SeqCst);
    }
}

pub fn cancel_active_download() {
    let g = ACTIVE_DOWNLOADS.lock_safe();
    for entry in g.values() {
        entry.cancel.store(true, Ordering::SeqCst);
    }
}

impl OcrStorageStatus {
    /// Refresh only the in-memory progress counters; never touch the file system.
    pub fn refresh_progress(&mut self) {
        let active = ACTIVE_DOWNLOADS.lock_safe();
        self.any_downloading = !active.is_empty();
        for item in &mut self.components {
            let task = active.get(&item.id);
            item.downloading = task.is_some();
            item.download_progress = task.map_or(0.0, |d| d.progress);
            item.download_text = task.map(|d| d.status_text.clone()).unwrap_or_default();
        }
    }
}

pub fn get_storage_status() -> OcrStorageStatus {
    let runtime_pending = is_runtime_pending_delete();
    let runtime_ok = is_runtime_installed();
    let active_snap: HashMap<String, (f32, String)> = {
        let g = ACTIVE_DOWNLOADS.lock_safe();
        g.iter()
            .map(|(k, v)| (k.clone(), (v.progress, v.status_text.clone())))
            .collect()
    };
    let any_downloading = !active_snap.is_empty();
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
        let (downloading, download_progress, download_text) = match active_snap.get(spec.id) {
            Some((prog, txt)) => (true, *prog, txt.clone()),
            None => (false, 0.0, String::new()),
        };
        components.push(OcrComponentStatus {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            desc: spec.desc.to_string(),
            approx_size: spec.approx_size.to_string(),
            installed,
            size_bytes,
            pending_delete,
            downloading,
            download_progress,
            download_text,
        });
    }

    OcrStorageStatus {
        root_dir: ocr_root_dir().to_string_lossy().to_string(),
        total_bytes,
        runtime_installed: runtime_ok,
        any_downloading,
        components,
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

#[allow(clippy::too_many_arguments)]
async fn download_file_streaming(
    http: &reqwest::Client,
    urls: &[String],
    dest_part: &Path,
    component_id: &str,
    label: &str,
    prog_start: f32,
    prog_span: f32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if let Some(parent) = dest_part.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
    }
    let mut last_err = String::new();
    for url in urls {
        if cancel.load(Ordering::SeqCst) {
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
            if cancel.load(Ordering::SeqCst) {
                failed = Some("已取消下载".to_string());
                break;
            }
            match chunk_res {
                Ok(bytes) => {
                    if component_id == COMP_MFD && dest_part.ends_with(MFD_FILE)
                        && downloaded + bytes.len() as u64 > MFD_SIZE
                    {
                        failed = Some("公式模型超出预期大小".into());
                        break;
                    }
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
                        format!("{label} {mb_done:.1} / {mb_tot:.1} MB")
                    } else {
                        format!("{label} {mb_done:.1} MB")
                    };
                    update_component_progress(component_id, prog_start + prog_span * frac, &text);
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
            let written = std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("解压 DLL 失败: {e}"))?;
            drop(out);
            if written < 100_000 {
                let _ = fs::remove_file(&tmp);
                return Err("解压得到的 onnxruntime.dll 文件异常过小".into());
            }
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
            let written = std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("解压动态库失败: {e}"))?;
            drop(out);
            if written < 100_000 {
                let _ = fs::remove_file(&tmp);
                return Err("解压得到的 ONNX Runtime 动态库异常过小".into());
            }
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

async fn install_runtime_locked(
    http: &reqwest::Client,
    component_id: &str,
    prog_start: f32,
    prog_span: f32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if is_runtime_installed() {
        return Ok(());
    }
    update_component_progress(component_id, prog_start, "等待运行库安装…");
    let _rt_guard = RUNTIME_INSTALL_LOCK.lock().await;
    if is_runtime_installed() {
        return Ok(());
    }
    if cancel.load(Ordering::SeqCst) {
        return Err("已取消下载".into());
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
        component_id,
        "ONNX Runtime",
        prog_start,
        prog_span * 0.85,
        cancel,
    )
    .await?;

    update_component_progress(
        component_id,
        prog_start + prog_span * 0.9,
        "正在解压运行库…",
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

fn looks_like_error_payload(prefix: &[u8]) -> bool {
    let s = String::from_utf8_lossy(prefix)
        .trim_start()
        .to_ascii_lowercase();
    s.starts_with("<!doctype")
        || s.starts_with("<html")
        || s.starts_with("<head")
        || s.starts_with("<?xml")
        || s.starts_with("{\"error\"")
}

fn validate_staged_model(model_id: &str, yml_path: &Path, onnx_path: &Path) -> Result<(), String> {
    let yml_raw =
        fs::read_to_string(yml_path).map_err(|e| format!("读取暂存配置文件失败: {e}"))?;
    if yml_raw.len() <= 64 || looks_like_error_payload(yml_raw.as_bytes()) {
        return Err("下载的模型配置文件内容异常（可能被镜像页拦截）".into());
    }
    if model_id.ends_with("_rec") {
        super::runtime::parse_rec_yml(&yml_raw)
            .map_err(|e| format!("识别模型配置校验失败: {e}"))?;
    } else {
        // Detection YAML must look like a real PaddleOCR config
        if !yml_raw.contains("PostProcess")
            && !yml_raw.contains("PreProcess")
            && !yml_raw.contains("thresh:")
        {
            return Err("检测模型配置文件格式异常，缺少有效参数".into());
        }
    }

    let onnx_meta =
        fs::metadata(onnx_path).map_err(|e| format!("读取模型权重信息失败: {e}"))?;
    if onnx_meta.len() <= 50_000 {
        return Err("下载的模型权重文件异常过小，已中止安装".into());
    }
    let mut head = [0u8; 64];
    let mut f = fs::File::open(onnx_path).map_err(|e| format!("打开模型权重失败: {e}"))?;
    let n = std::io::Read::read(&mut f, &mut head).unwrap_or(0);
    if looks_like_error_payload(&head[..n]) {
        return Err("下载的模型权重内容为错误页面，已中止安装".into());
    }
    Ok(())
}

fn swap_staged_dir(staging_dir: &Path, target_dir: &Path) -> Result<(), String> {
    let backup_dir = target_dir.with_extension("bak");
    if backup_dir.exists() {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    let had_existing = target_dir.exists();
    if had_existing {
        fs::rename(target_dir, &backup_dir).map_err(|e| format!("备份旧模型目录失败: {e}"))?;
    }
    if let Err(e) = fs::rename(staging_dir, target_dir) {
        if had_existing {
            let _ = fs::rename(&backup_dir, target_dir);
        }
        let _ = fs::remove_dir_all(staging_dir);
        return Err(format!("切换新模型目录失败: {e}"));
    }
    if had_existing {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    Ok(())
}

async fn install_model(
    http: &reqwest::Client,
    spec: &OcrComponentSpec,
    mirror: &str,
    prog_start: f32,
    prog_span: f32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let repo = spec
        .hf_repo
        .ok_or_else(|| format!("组件 {} 不是可下载模型", spec.id))?;
    let target_dir = model_dir(spec.id);
    let root_models = models_dir();
    fs::create_dir_all(&root_models).map_err(|e| format!("创建模型目录失败: {e}"))?;
    let staging_dir = root_models.join(format!(
        "{}.staging.{}",
        spec.id,
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&staging_dir).map_err(|e| format!("创建暂存目录失败: {e}"))?;

    let hosts = mirror_hosts(mirror);
    let res: Result<(), String> = async {
        if spec.id == COMP_MFD {
            let file = staging_dir.join(MFD_FILE);
            let mut error = String::new();
            for host in hosts {
                let url = format!("https://{host}/{repo}/resolve/{MFD_REV}/{MFD_FILE}");
                let res = download_file_streaming(
                    http, &[url], &file, spec.id, "公式模型", prog_start, prog_span * 0.96, cancel,
                ).await;
                if cancel.load(Ordering::SeqCst) {
                    return Err("已取消下载".into());
                }
                if let Err(e) = res {
                    error = e;
                    continue;
                }
                update_component_progress(spec.id, 0.98, "正在校验公式模型…");
                let path = file.clone();
                if let Err(e) = tokio::task::spawn_blocking(move || verify_mfd(&path))
                    .await.map_err(|e| e.to_string())?
                {
                    error = e;
                    continue;
                }
                if cancel.load(Ordering::SeqCst) {
                    return Err("已取消下载".into());
                }
                return swap_staged_dir(&staging_dir, &target_dir);
            }
            return Err(error);
        }
        // 1. Download inference.yml into isolated staging directory
        let yml_urls: Vec<String> = hosts
            .iter()
            .map(|h| format!("https://{h}/{repo}/resolve/main/inference.yml"))
            .collect();
        let yml_staged = staging_dir.join("inference.yml");
        download_file_streaming(
            http,
            &yml_urls,
            &yml_staged,
            spec.id,
            "配置文件",
            prog_start,
            prog_span * 0.12,
            cancel,
        )
        .await?;

        // 2. Download inference.onnx into the same staging directory
        let onnx_urls: Vec<String> = hosts
            .iter()
            .map(|h| format!("https://{h}/{repo}/resolve/main/inference.onnx"))
            .collect();
        let onnx_staged = staging_dir.join("inference.onnx");
        download_file_streaming(
            http,
            &onnx_urls,
            &onnx_staged,
            spec.id,
            "模型权重",
            prog_start + prog_span * 0.12,
            prog_span * 0.84,
            cancel,
        )
        .await?;

        // 3. Validate both files together, then atomically swap staging -> live directory
        update_component_progress(
            spec.id,
            prog_start + prog_span * 0.97,
            "正在校验并安装模型…",
        );
        let model_id = spec.id.to_string();
        let stage_c = staging_dir.clone();
        let target_c = target_dir.clone();
        tokio::task::spawn_blocking(move || {
            validate_staged_model(&model_id, &yml_staged, &onnx_staged)?;
            if target_c.exists() {
                super::runtime::unload_text_sessions();
            }
            swap_staged_dir(&stage_c, &target_c)
        })
        .await
        .map_err(|e| format!("模型安装校验线程异常: {e}"))??;
        Ok(())
    }
    .await;

    if res.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    res
}

/// Download a component concurrently with other components.
/// When downloading a model and `ort_runtime` is not yet installed, serializes the one-time
/// runtime install via `RUNTIME_INSTALL_LOCK` and then downloads all requested models in parallel.
pub async fn download_component(
    http: &reqwest::Client,
    component_id: &str,
    mirror: &str,
) -> Result<String, String> {
    require_model_owner()?;
    let spec = OCR_COMPONENT_SPECS
        .iter()
        .find(|s| s.id == component_id)
        .ok_or_else(|| format!("未知 OCR 组件: {component_id}"))?;

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut g = ACTIVE_DOWNLOADS.lock_safe();
        if g.contains_key(component_id) {
            return Err(format!("{} 正在下载中", spec.name));
        }
        g.insert(
            component_id.to_string(),
            ActiveDownload {
                progress: 0.02,
                status_text: "准备下载…".into(),
                cancel: Arc::clone(&cancel),
            },
        );
    }

    let res = if component_id == COMP_ORT_RUNTIME {
        install_runtime_locked(http, component_id, 0.0, 1.0, &cancel)
            .await
            .map(|_| "✓ ONNX Runtime CPU 运行库已就绪".to_string())
    } else if !is_runtime_installed() {
        if let Err(e) = install_runtime_locked(http, component_id, 0.0, 0.55, &cancel).await {
            Err(e)
        } else {
            install_model(http, spec, mirror, 0.55, 0.45, &cancel)
                .await
                .map(|_| format!("✓ 已安装运行库与 {}", spec.name))
        }
    } else {
        install_model(http, spec, mirror, 0.0, 1.0, &cancel)
            .await
            .map(|_| format!("✓ {} 已下载就绪", spec.name))
    };

    ACTIVE_DOWNLOADS.lock_safe().remove(component_id);
    res
}

/// Delete a single component (unloads active ONNX sessions first).
pub fn delete_component(component_id: &str) -> Result<String, String> {
    require_model_owner()?;
    if !OCR_COMPONENT_SPECS.iter().any(|s| s.id == component_id) {
        return Err("未知 OCR 组件".into());
    }
    if (component_id == COMP_ORT_RUNTIME && has_active_downloads())
        || ACTIVE_DOWNLOADS.lock_safe().contains_key(component_id) {
        return Err("该组件正在下载中，请先取消下载".into());
    }
    if component_id == COMP_ORT_RUNTIME {
        super::runtime::unload_all_sessions();
        return delete_runtime_dir();
    }
    if component_id == COMP_MFD {
        super::formula::unload(0);
    } else {
        super::runtime::unload_text_sessions();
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
            let _ = fs::create_dir_all(&rdir);
            let _ = fs::write(pending_delete_marker(), b"1");
            Ok("已停用 ONNX Runtime，运行库文件将在下次重启软件时自动移除".into())
        }
    }
}

/// One-click delete for all downloaded PP-OCRv6 models and the ONNX Runtime library.
pub fn delete_all_ppocr() -> Result<String, String> {
    require_model_owner()?;
    if has_active_downloads() {
        return Err("请先等待或取消正在进行的下载任务".into());
    }
    super::runtime::unload_all_sessions();
    let mdir = models_dir();
    if mdir.exists() {
        fs::remove_dir_all(&mdir).map_err(|e| format!("清理模型目录失败: {e}"))?;
    }
    let rt_msg = delete_runtime_dir()?;
    if is_runtime_pending_delete() {
        Ok(format!("已删除全部 OCR 模型；{rt_msg}"))
    } else {
        let _ = fs::remove_dir_all(ocr_root_dir());
        Ok("已一键清空 ONNX Runtime 运行库与全部 OCR 模型".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_cover_runtime_and_all_models() {
        let ids: Vec<&str> = OCR_COMPONENT_SPECS.iter().map(|s| s.id).collect();
        assert!(ids.contains(&COMP_ORT_RUNTIME));
        assert!(ids.contains(&COMP_MFD));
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

    #[test]
    fn interrupted_formula_install_recovers_previous_model() {
        let root = std::env::temp_dir().join(format!("mfd_test_{}", uuid::Uuid::new_v4()));
        let live = root.join(COMP_MFD);
        let backup = live.with_extension("bak");
        let staging = live.with_extension(format!("staging.{}", uuid::Uuid::new_v4().simple()));
        let foreign = root.join("other.bak");
        let malformed = live.with_extension("staging.1");
        fs::create_dir_all(&foreign).unwrap();
        fs::create_dir_all(&malformed).unwrap();
        fs::create_dir_all(&backup).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(backup.join(MFD_FILE), b"previous").unwrap();
        fs::write(staging.join(MFD_FILE), b"truncated").unwrap();
        assert!(verify_mfd(&staging.join(MFD_FILE)).is_err());
        recover_model_dirs(&root);
        assert_eq!(fs::read(live.join(MFD_FILE)).unwrap(), b"previous");
        assert!(!staging.exists());
        assert!(foreign.exists() && malformed.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staged_model_validation_and_atomic_swap_protect_live_dir() {
        let root = std::env::temp_dir().join(format!(
            "hoverdict_ppocr_stage_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let staging = root.join("ppocrv6_tiny_rec.staging.1");
        let target = root.join("ppocrv6_tiny_rec");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("inference.yml"), "old_version").unwrap();

        let yml = staging.join("inference.yml");
        let onnx = staging.join("inference.onnx");

        // HTML error page disguised as onnx must be rejected
        let valid_rec_yml = format!(
            "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - a\n  - b\n{}\n",
            "  - c\n".repeat(20)
        );
        fs::write(&yml, &valid_rec_yml).unwrap();
        let mut fake_html = b"<!DOCTYPE html><html><body>502 Bad Gateway</body></html>".to_vec();
        fake_html.resize(60_000, b' ');
        fs::write(&onnx, &fake_html).unwrap();
        assert!(validate_staged_model(PPOCR_REC_TINY, &yml, &onnx).is_err());
        // Existing live directory stays untouched on validation failure
        assert_eq!(
            fs::read_to_string(target.join("inference.yml")).unwrap(),
            "old_version"
        );

        // Valid staged pair passes validation and atomically replaces live directory
        let mut valid_onnx = vec![0x08u8, 0x07, 0x12, 0x04];
        valid_onnx.resize(60_000, 0x01);
        fs::write(&onnx, &valid_onnx).unwrap();
        validate_staged_model(PPOCR_REC_TINY, &yml, &onnx).unwrap();
        swap_staged_dir(&staging, &target).unwrap();
        assert!(!staging.exists());
        assert!(!target.with_extension("bak").exists());
        assert!(fs::read_to_string(target.join("inference.yml"))
            .unwrap()
            .contains("character_dict:"));

        let _ = fs::remove_dir_all(&root);
    }
}
