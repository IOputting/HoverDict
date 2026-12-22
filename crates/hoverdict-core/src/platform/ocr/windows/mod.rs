//! Windows OCR (Windows.Media.Ocr) and interactive Win32 GDI area-snip modules.

pub(super) mod win_ocr;
pub(super) mod win_snip;

use image::{GrayImage, RgbImage};
use std::path::PathBuf;

use super::word_hit::OcrBox;
pub(super) use win_ocr::WinOcrLinesOutcome;

pub(super) fn run_windows_ocr(path: &PathBuf) -> Option<String> {
    win_ocr::ocr_file(path)
}

pub(super) fn run_windows_ocr_rgb(rgb: &RgbImage) -> Option<String> {
    win_ocr::ocr_rgb(rgb)
}

pub(super) fn run_windows_ocr_lines(path: &PathBuf) -> WinOcrLinesOutcome {
    win_ocr::ocr_file_lines(path)
}

pub(super) fn run_windows_ocr_rgb_lines(rgb: &RgbImage) -> WinOcrLinesOutcome {
    win_ocr::ocr_rgb_lines(rgb)
}

pub(super) fn run_windows_ocr_boxes_rgb(rgb: &RgbImage, scale: u32) -> Vec<Vec<OcrBox>> {
    win_ocr::ocr_boxes_from_rgb(rgb, scale)
}

pub(super) fn run_windows_ocr_boxes_rgb_en(rgb: &RgbImage, scale: u32) -> Vec<OcrBox> {
    win_ocr::ocr_boxes_from_rgb_en(rgb, scale)
}

pub(super) fn run_windows_ocr_boxes_gray(gray: &GrayImage, scale: i32) -> Vec<Vec<OcrBox>> {
    win_ocr::ocr_boxes_from_gray(gray, scale)
}
