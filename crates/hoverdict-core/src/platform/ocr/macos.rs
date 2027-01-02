use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

use super::word_hit::OcrBox;
use super::OcrBlock;

const MACOS_OCR_HELPER_BYTES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/macos_ocr_helper"));

fn install_helper(dir: &std::path::Path) -> std::io::Result<PathBuf> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    std::fs::create_dir_all(dir)?;
    let hash = MACOS_OCR_HELPER_BYTES.iter().fold(14695981039346656037u64,
        |h, b| (h ^ u64::from(*b)).wrapping_mul(1099511628211));
    let bin = dir.join(format!("ocr-helper-{hash:016x}"));
    if bin.symlink_metadata().is_ok_and(|m| m.is_file()
        && m.permissions().mode() & 0o777 == 0o700
        && m.len() == MACOS_OCR_HELPER_BYTES.len() as u64)
        && std::fs::read(&bin).is_ok_and(|b| b == MACOS_OCR_HELPER_BYTES) {
        return Ok(bin);
    }
    let tmp = dir.join(format!(".helper-{}", uuid::Uuid::new_v4()));
    let result = std::fs::write(&tmp, MACOS_OCR_HELPER_BYTES)
        .and_then(|_| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)))
        .and_then(|_| std::fs::rename(&tmp, &bin));
    if result.is_err() { let _ = std::fs::remove_file(tmp); }
    result.map(|_| bin)
}

fn bundle_helper(exe: &std::path::Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    if !macos.ends_with("MacOS") || !contents.ends_with("Contents")
        || contents.parent()?.extension()? != "app"
    {
        return None;
    }
    Some(contents.join("Helpers/macos_ocr_helper"))
}

#[test]
fn helper_only_resolves_in_an_application_bundle() {
    assert_eq!(
        bundle_helper(std::path::Path::new("/Applications/My App.app/Contents/MacOS/hoverdict")),
        Some(PathBuf::from("/Applications/My App.app/Contents/Helpers/macos_ocr_helper")),
    );
    assert!(bundle_helper(std::path::Path::new("/usr/local/bin/hoverdict")).is_none());
    assert!(bundle_helper(std::path::Path::new("/tmp/Contents/MacOS/hoverdict")).is_none());
}

pub(super) fn get_macos_ocr_helper() -> Result<PathBuf, String> {
    let bundled = std::env::current_exe().ok().and_then(|p| bundle_helper(&p));
    if let Some(helper) = bundled.filter(|path| {
        path.symlink_metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }) {
        return Ok(helper);
    }
    install_helper(&crate::core::config::cache_dir()).map_err(|e| format!("无法安装 Vision 助手: {e}"))
}

struct HelperDaemon {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for HelperDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl HelperDaemon {
    fn spawn() -> Result<Self, String> {
        let helper = get_macos_ocr_helper()?;
        let mut child = Command::new(helper)
            .args(["daemon", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("助手守护启动失败: {e}"))?;
        let stdin = child.stdin.take().ok_or("助手输入不可用")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("助手输出不可用")?);
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    fn request(
        &mut self,
        line: &str,
        timeout: std::time::Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(i32, String), String> {
        use std::os::unix::io::AsRawFd;
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("助手写入失败: {e}"))?;
        let deadline = std::time::Instant::now() + timeout;
        let fd = self.stdout.get_ref().as_raw_fd();
        let mut out = String::new();
        let mut buf = String::new();
        loop {
            if self.stdout.buffer().is_empty() {
                loop {
                    if cancelled() {
                        return Err("识别已取消".into());
                    }
                    let rem = deadline.saturating_duration_since(std::time::Instant::now());
                    if rem.is_zero() {
                        return Err("Vision 助手响应超时".into());
                    }
                    let wait_ms = rem.as_millis().min(100) as i32;
                    let mut pfd = libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
                    if rc > 0 {
                        break;
                    } else if rc < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(format!("助手轮询失败: {err}"));
                    }
                }
            }
            buf.clear();
            let n = self
                .stdout
                .read_line(&mut buf)
                .map_err(|e| format!("助手读取失败: {e}"))?;
            if n == 0 {
                return Err("助手意外退出".into());
            }
            let trimmed = buf.trim_end_matches(['\r', '\n']);
            if let Some(rest) = trimmed.strip_prefix("<<<HD_END:") {
                if let Some(code_str) = rest.strip_suffix(">>>") {
                    let code = code_str.parse::<i32>().unwrap_or(1);
                    return Ok((code, out));
                }
            }
            out.push_str(&buf);
        }
    }
}

static OCR_DAEMON: Mutex<Option<HelperDaemon>> = Mutex::new(None);

pub(super) fn shutdown_ocr() {
    let mut guard = OCR_DAEMON.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

pub(super) fn prewarm_daemon() {
    let mut guard = OCR_DAEMON.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        if let Ok(mut d) = HelperDaemon::spawn() {
            if d.request("ping", std::time::Duration::from_secs(5), &|| false)
                .is_ok()
            {
                *guard = Some(d);
            }
        }
    }
}

fn run_daemon(
    mode: &str,
    path: &std::path::Path,
    extra: &[String],
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    if cancelled() {
        return Err("识别已取消".into());
    }
    let mut req_line = format!("{mode}\t{}", path.display());
    for arg in extra {
        req_line.push('\t');
        req_line.push_str(arg);
    }
    let mut guard = OCR_DAEMON.lock().unwrap_or_else(|e| e.into_inner());
    if cancelled() {
        return Err("识别已取消".into());
    }
    for attempt in 0..2 {
        if guard.is_none() {
            *guard = Some(HelperDaemon::spawn()?);
        }
        let res =
            guard
                .as_mut()
                .unwrap()
                .request(&req_line, std::time::Duration::from_secs(15), cancelled);
        match res {
            Ok((0, output)) => return Ok(output),
            Ok((2, _)) => return Err("Vision 无法解码图片".into()),
            Ok((3, _)) => return Err("Vision 文字识别失败".into()),
            Ok((code, _)) => return Err(format!("助手异常退出 Some({code})")),
            Err(e) => {
                *guard = None;
                if cancelled() || attempt == 1 {
                    return Err(e);
                }
            }
        }
    }
    Err("助手运行失败".into())
}

fn run(mode: &str, path: &std::path::Path, extra: &[String]) -> Result<String, String> {
    if mode == "select" {
        return run_oneshot(mode, path, extra, &|| false);
    }
    run_daemon(mode, path, extra, &|| false)
}

fn run_cancellable(
    mode: &str,
    path: &std::path::Path,
    extra: &[String],
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    if mode == "select" {
        return run_oneshot(mode, path, extra, cancelled);
    }
    run_daemon(mode, path, extra, cancelled)
}

fn run_oneshot(
    mode: &str,
    path: &std::path::Path,
    extra: &[String],
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    use std::io::Read;
    let launch = || Command::new(get_macos_ocr_helper()?).arg(mode).arg(path).args(extra)
        .stdout(Stdio::piped()).spawn().map_err(|e| format!("助手启动失败: {e}"));
    let mut child = launch().or_else(|_| launch())?;
    let mut pipe = child.stdout.take().ok_or("助手输出不可用")?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        pipe.read_to_string(&mut text).map(|_| text)
    });
    let start = std::time::Instant::now();
    let timeout = match mode {
        "select" => 120,
        "boxes" => 8,
        _ => 20,
    };
    let status = loop {
        if cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("识别已取消".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed().as_secs() < timeout =>
                std::thread::sleep(std::time::Duration::from_millis(10)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(other.err().map_or_else(|| "助手运行超时".into(), |e| e.to_string()));
            }
        }
    };
    let output = reader.join().map_err(|_| "助手输出线程失败")?.map_err(|e| e.to_string())?;
    match status.code() {
        Some(0) => Ok(output),
        Some(2) => Err("Vision 无法解码图片".into()),
        Some(3) => Err("Vision 文字识别失败".into()),
        code => Err(format!("助手异常退出 {code:?}")),
    }
}

#[cfg(test)]
pub(super) fn run_macos_ocr(path: &std::path::Path) -> Result<String, String> {
    run_macos_ocr_cancellable(path, &|| false)
}

pub(super) fn run_macos_ocr_cancellable(
    path: &std::path::Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    run_cancellable("text", path, &[], cancelled)
}

pub(super) fn select_rect() -> Result<Option<[i32; 4]>, String> {
    let raw = run("select", std::path::Path::new("-"), &[])?;
    if raw.trim().is_empty() { return Ok(None); }
    let fields: Vec<_> = raw.split_whitespace().map(str::parse::<i32>)
        .collect::<Result<_, _>>().map_err(|_| "框选坐标无效")?;
    match fields.as_slice() {
        &[x,y,w,h] if w > 0 && h > 0 => Ok(Some([x,y,w,h])),
        _ => Err("框选范围无效".into()),
    }
}

#[cfg(test)]
#[test]
fn helper_recovers_and_distinguishes_blank_from_damage() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let bin = install_helper(&dir).unwrap();
    std::fs::write(&bin, vec![0; MACOS_OCR_HELPER_BYTES.len()]).unwrap();
    install_helper(&dir).unwrap();
    assert_eq!(std::fs::read(&bin).unwrap(), MACOS_OCR_HELPER_BYTES);
    std::fs::remove_file(&bin).unwrap();
    install_helper(&dir).unwrap();
    let file = dir.join("test.png");
    std::fs::write(&file, b"broken").unwrap();
    assert!(run_macos_ocr(&file).unwrap_err().contains("解码"));
    image::RgbImage::new(640,480).save(&file).unwrap();
    assert!(run_macos_ocr(&file).unwrap().trim().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

pub(super) fn run_macos_ocr_boxes(
    png_bytes: &[u8],
    img_w: u32,
    img_h: u32,
    scale: i32,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<OcrBox>> {
    if cancelled() {
        return None;
    }
    let tmp = crate::core::cache::create_owned_temp_path("hd_macocr", "png").ok()?;
    let result = std::fs::write(&tmp, png_bytes).map_err(|e| e.to_string())
        .and_then(|_| run_cancellable("boxes", &tmp, &[img_w.to_string(), img_h.to_string()], cancelled));
    let _ = std::fs::remove_file(&tmp);
    if cancelled() { return None; }
    let raw = result.inspect_err(|e| crate::core::log::warn("ocr", e)).ok()?;
    let mut boxes = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let raw_trimmed = cols[4].trim();
        if raw_trimmed.is_empty() {
            continue;
        }
        // Keep raw text intact so `word_hit::split_outer_punct_boxes` preserves punctuation bounds.
        let text = raw_trimmed.to_string();
        let x: i32 = cols[0].parse().unwrap_or(0);
        let y: i32 = cols[1].parse().unwrap_or(0);
        let w: i32 = cols[2].parse().unwrap_or(0);
        let h: i32 = cols[3].parse().unwrap_or(0);
        if w <= 0 || h <= 0 {
            continue;
        }
        let rw = (w / scale).max(1);
        let rh = (h / scale).max(1);
        if rh > 140 {
            continue;
        }
        boxes.push(OcrBox {
            text,
            x: x / scale,
            y: y / scale,
            w: rw,
            h: rh,
        });
    }
    if boxes.is_empty() {
        None
    } else {
        Some(boxes)
    }
}

pub(super) fn run_macos_ocr_lines_cancellable(
    path: &std::path::Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<OcrBlock>, u32, u32), String> {
    if cancelled() {
        return Err("识别已取消".into());
    }
    let (ow, oh) = image::image_dimensions(path).map_err(|_| "Vision 图片尺寸无效")?;
    let raw = run_cancellable("lines", path, &[], cancelled)?;
    let mut lines = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let text = cols[4].trim();
        if text.is_empty() {
            continue;
        }
        let x: i32 = cols[0].parse().unwrap_or(0);
        let y: i32 = cols[1].parse().unwrap_or(0);
        let w: i32 = cols[2].parse().unwrap_or(0);
        let h: i32 = cols[3].parse().unwrap_or(0);
        if w <= 0 || h <= 0 {
            continue;
        }
        lines.push(OcrBlock {
            text: text.to_string(),
            x,
            y,
            w,
            h,
            line_count: 1,
            avg_line_h: h,
        });
    }
    Ok((lines, ow, oh))
}
