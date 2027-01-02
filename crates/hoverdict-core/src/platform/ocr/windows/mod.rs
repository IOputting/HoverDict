//! Windows OCR (Windows.Media.Ocr) and interactive Win32 GDI area-snip modules.

pub(super) mod win_ocr;
pub(super) mod win_snip;

use image::{GrayImage, RgbImage};
use std::path::PathBuf;

use super::word_hit::OcrBox;
pub(super) use win_ocr::WinOcrLinesOutcome;

pub(super) fn run_windows_ocr_cancellable(
    path: &PathBuf,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    win_ocr::ocr_file_cancellable(path, is_cancelled)
}

pub(super) fn run_windows_ocr_rgb_cancellable(
    rgb: &RgbImage,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    win_ocr::ocr_rgb_cancellable(rgb, is_cancelled)
}

pub(super) fn run_windows_ocr_rgb_lines_cancellable(
    rgb: &RgbImage,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> WinOcrLinesOutcome {
    win_ocr::ocr_rgb_lines_cancellable(rgb, is_cancelled)
}

pub(super) fn run_windows_ocr_boxes_rgb(rgb: &RgbImage, scale: u32) -> Vec<Vec<OcrBox>> {
    win_ocr::ocr_boxes_from_rgb(rgb, scale)
}

pub(super) fn windows_has_english_engine() -> bool {
    win_ocr::has_english_engine()
}

pub(super) fn run_windows_ocr_boxes_rgb_en(rgb: &RgbImage, scale: u32) -> Vec<OcrBox> {
    win_ocr::ocr_boxes_from_rgb_en(rgb, scale)
}

pub(super) fn run_windows_ocr_boxes_gray(gray: &GrayImage, scale: i32) -> Vec<Vec<OcrBox>> {
    win_ocr::ocr_boxes_from_gray(gray, scale)
}
