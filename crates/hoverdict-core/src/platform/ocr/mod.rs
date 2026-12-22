//! Local OCR: interactive area screenshot + dark-mode-aware hover word hit-test.

mod blocks;
mod hover;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod preprocess;
mod tesseract;
mod text_score;
#[cfg(target_os = "windows")]
mod windows;
mod word_hit;

#[cfg(test)]
use image::RgbImage;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;

pub use blocks::OcrBlock;
pub use hover::ocr_word_at_crop_cancellable;
#[allow(unused_imports)]
pub use hover::ocr_word_at_crop_with_hints;
pub use text_score::clean_ocr_text;
pub use word_hit::HoverOcrHints;

use blocks::group_lines_into_blocks;
#[cfg(test)]
use hover::{crop_hover_fingerprint, hover_crop_cache_get, hover_crop_cache_put};
#[cfg(target_os = "macos")]
use macos::{get_macos_ocr_helper, run_macos_ocr, run_macos_ocr_lines};
#[cfg(test)]
use preprocess::{extract_color_contrast_crop, extract_white_text_mask};
use preprocess::{encode_pgm, pad_white, preprocess_crop_f32};
use tesseract::{parse_tsv_lines, run_tesseract_region};
use text_score::{looks_garbled_latin, score_ocr_text};
#[cfg(target_os = "windows")]
use windows::{run_windows_ocr, run_windows_ocr_lines, win_ocr, win_snip};
#[cfg(test)]
use word_hit::{
    clean_word_token, find_mixed_latin_reocr_rect, find_mixed_latin_reocr_rects,
    has_consensus_early_return, hit_test, hit_test_below_icon, hit_test_candidate, is_strong_hit,
    merge_tight_fragments, select_best_candidate, HitCandidate, HitTier, OcrBox,
};
/// Perform OCR on an image file and return `(full_text, visual_blocks, img_w, img_h)`
/// so in-place overlay translation can replace each paragraph/option/section individually.
pub fn ocr_image_blocks(path: &PathBuf) -> Result<(String, Vec<OcrBlock>, u32, u32), String> {
    #[cfg(target_os = "windows")]
    if let Some((lines, w, h)) = run_windows_ocr_lines(path) {
        let blocks = group_lines_into_blocks(lines);
        if !blocks.is_empty() {
            let full = blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return Ok((full, blocks, w, h));
        }
    }

    #[cfg(target_os = "macos")]
    if let Some((lines, w, h)) = run_macos_ocr_lines(path) {
        let blocks = group_lines_into_blocks(lines);
        if !blocks.is_empty() {
            let full = blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return Ok((full, blocks, w, h));
        }
    }

    let img = image::open(path).map_err(|e| e.to_string())?.to_rgb8();
    let (ow, oh) = img.dimensions();
    // Upscale 1x screen captures so small 11-13px UI/web fonts reach ~20-26px glyph height
    // that Tesseract 5 expects, using 1.5x for large captures to keep OCR fast (~1.5s).
    let scale: f32 = if ow.min(oh) < 180 && ow.max(oh) < 900 {
        3.0
    } else if ow.max(oh) <= 900 {
        2.0
    } else if ow.max(oh) <= 1900 && ow.min(oh) < 1200 {
        1.5
    } else {
        1.0
    };
    let gray = pad_white(&preprocess_crop_f32(&img, scale), 12);
    let pgm = encode_pgm(&gray);
    // Prefer --psm 3 (automatic page segmentation) so multi-column layouts, tables, and
    // UI dialogs stay cleanly separated; fall back to --psm 6 if --psm 3 finds no lines.
    let mut lines = run_tesseract_region(&pgm, "3", true)
        .map(|tsv| parse_tsv_lines(&tsv, scale, 12))
        .unwrap_or_default();
    if lines.is_empty() {
        let tsv = run_tesseract_region(&pgm, "6", true)
            .ok_or_else(|| "Tesseract OCR 失败，请确认已安装 tesseract-ocr".to_string())?;
        lines = parse_tsv_lines(&tsv, scale, 12);
    }
    let blocks = group_lines_into_blocks(lines);
    let full = blocks
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok((full, blocks, ow.max(1), oh.max(1)))
}

pub fn ocr_image_file(path: &PathBuf) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    if let Some(raw) = run_windows_ocr(path) {
        return Ok(clean_ocr_text(&raw));
    }

    #[cfg(target_os = "macos")]
    if let Some(raw) = run_macos_ocr(path) {
        return Ok(clean_ocr_text(&raw));
    }

    let img = image::open(path).map_err(|e| e.to_string())?.to_rgb8();
    let (ow, oh) = img.dimensions();
    let scale: f32 = if ow.min(oh) < 180 && ow.max(oh) < 900 {
        3.0
    } else if ow.max(oh) <= 900 {
        2.0
    } else if ow.max(oh) <= 1900 && ow.min(oh) < 1200 {
        1.5
    } else {
        1.0
    };
    let gray = pad_white(&preprocess_crop_f32(&img, scale), 12);
    let pgm = encode_pgm(&gray);
    let raw = run_tesseract_region(&pgm, "3", false)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| run_tesseract_region(&pgm, "6", false))
        .ok_or_else(|| "Tesseract OCR 失败，请确认已安装 tesseract-ocr".to_string())?;
    Ok(clean_ocr_text(&raw))
}


/// Pre-warm platform OCR engines in the background at startup
/// so the very first screenshot OCR or hover lookup on a fresh install is instant.
pub fn prewarm_ocr() {
    #[cfg(target_os = "windows")]
    {
        win_ocr::prewarm();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = get_macos_ocr_helper();
    }
}


pub struct CapturedArea {
    pub path: PathBuf,
    pub rect: Option<[i32; 4]>,
    pub rect_is_logical: bool,
}

pub async fn capture_interactive_area() -> Option<CapturedArea> {
    #[cfg(target_os = "linux")]
    {
        linux::capture_interactive_area().await
    }

    #[cfg(target_os = "macos")]
    {
        if !crate::platform::screencast::ensure_screen_capture_permission() {
            return None;
        }
        let out = std::env::temp_dir()
            .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
        let status = tokio::task::spawn_blocking({
            let o = out.clone();
            move || Command::new("screencapture").args(["-i", "-x"]).arg(&o).status()
        })
        .await
        .ok()?
        .ok()?;
        if status.success() && out.exists() {
            Some(CapturedArea {
                path: out,
                rect: None,
                rect_is_logical: false,
            })
        } else {
            None
        }
    }

    #[cfg(target_os = "windows")]
    {
        tokio::task::spawn_blocking(win_snip::capture_area)
            .await
            .ok()
            .flatten()
            .map(|(path, rect)| CapturedArea {
                path,
                rect: Some(rect),
                rect_is_logical: false,
            })
    }
}

#[cfg(test)]
mod tests;
