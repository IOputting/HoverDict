use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use super::word_hit::{clean_word_token, OcrBox};
use super::OcrBlock;

const MACOS_OCR_HELPER_BYTES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/macos_ocr_helper"));

pub(super) fn get_macos_ocr_helper() -> Option<&'static PathBuf> {
    static HELPER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    HELPER
        .get_or_init(|| {
            let mut h: u64 = 14695981039346656037;
            for b in MACOS_OCR_HELPER_BYTES {
                h ^= *b as u64;
                h = h.wrapping_mul(1099511628211);
            }
            let dir = crate::core::config::cache_dir();
            let _ = std::fs::create_dir_all(&dir);
            let bin_name = format!("ocr-helper-{h:016x}");
            let bin = dir.join(&bin_name);
            if bin
                .metadata()
                .map(|m| m.is_file() && m.len() == MACOS_OCR_HELPER_BYTES.len() as u64)
                .unwrap_or(false)
            {
                let _ = std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755));
                return Some(bin);
            }

            // Clean up older extracted helper versions in cache_dir
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        if name.starts_with("ocr-helper-") && name != bin_name {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
            }

            let tmp_bin = dir.join(format!(
                "{bin_name}.{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));
            if std::fs::write(&tmp_bin, MACOS_OCR_HELPER_BYTES).is_err() {
                let _ = std::fs::remove_file(&tmp_bin);
                return None;
            }
            if std::fs::set_permissions(&tmp_bin, std::fs::Permissions::from_mode(0o755)).is_err() {
                let _ = std::fs::remove_file(&tmp_bin);
                return None;
            }
            if std::fs::rename(&tmp_bin, &bin).is_ok() {
                return Some(bin);
            }
            let _ = std::fs::remove_file(&tmp_bin);
            if bin.is_file() {
                return Some(bin);
            }
            None
        })
        .as_ref()
}

pub(super) fn run_macos_ocr(path: &PathBuf) -> Option<String> {
    let helper = get_macos_ocr_helper()?;
    let out = Command::new(helper).arg("text").arg(path).output().ok()?;
    if out.status.success() {
        let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !txt.is_empty() {
            return Some(txt);
        }
    }
    None
}

pub(super) fn run_macos_ocr_boxes(
    png_bytes: &[u8],
    img_w: u32,
    img_h: u32,
    scale: i32,
) -> Option<Vec<OcrBox>> {
    let helper = get_macos_ocr_helper()?;
    let tmp = crate::core::cache::create_owned_temp_path("hd_macocr", "png").ok()?;
    std::fs::write(&tmp, png_bytes).ok()?;

    let out = Command::new(helper)
        .args(["boxes"])
        .arg(&tmp)
        .arg(img_w.to_string())
        .arg(img_h.to_string())
        .output()
        .ok();
    let _ = std::fs::remove_file(&tmp);
    let out = out?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut boxes = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let text = clean_word_token(cols[4]);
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
        let rw = (w / scale).max(1);
        let rh = (h / scale).max(1);
        if rh > 140 {
            continue;
        }
        boxes.push(OcrBox {
            text: text.to_string(),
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

pub(super) fn run_macos_ocr_lines(path: &PathBuf) -> Option<(Vec<OcrBlock>, u32, u32)> {
    let helper = get_macos_ocr_helper()?;
    let (ow, oh) = image::image_dimensions(path).ok()?;
    let out = Command::new(helper).arg("lines").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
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
    if lines.is_empty() {
        None
    } else {
        Some((lines, ow, oh))
    }
}
