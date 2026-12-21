//! Windows.Media.Ocr line-block tiling and hover word-box extraction.

use std::path::PathBuf;
use windows::Media::Ocr::{OcrEngine, OcrResult};

use super::super::super::preprocess::{
    binarize_crop_adaptive, extract_white_text_mask, pad_border_rgb, pad_white,
};
use super::super::super::word_hit::{
    clean_word_token, filter_en_boxes_overlapping_cjk, is_cjk, split_mixed_script_boxes, OcrBox,
};
use super::super::super::{looks_garbled_latin, score_ocr_text, OcrBlock};
use super::{ocr_result_text, recognize_all_langs_rgba, recognize_en_only_rgba, recognize_rgba};

fn extract_line_blocks(res: &OcrResult, scale_x: f32, scale_y: f32) -> Vec<OcrBlock> {
    let Ok(lines) = res.Lines() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..lines.Size().unwrap_or(0) {
        let Ok(line) = lines.GetAt(i) else { continue };
        let Ok(words) = line.Words() else { continue };
        let mut spans: Vec<(String, i32, i32, i32, i32)> = Vec::new();
        for j in 0..words.Size().unwrap_or(0) {
            let Ok(w) = words.GetAt(j) else { continue };
            let Ok(r) = w.BoundingRect() else { continue };
            if r.Width <= 0.0 || r.Height <= 0.0 {
                continue;
            }
            let txt = w
                .Text()
                .map(|t| t.to_string().trim().to_string())
                .unwrap_or_default();
            if txt.is_empty() {
                continue;
            }
            let x0 = (r.X / scale_x).floor() as i32;
            let y0 = (r.Y / scale_y).floor() as i32;
            let x1 = ((r.X + r.Width) / scale_x).ceil().max((x0 + 1) as f32) as i32;
            let y1 = ((r.Y + r.Height) / scale_y).ceil().max((y0 + 1) as f32) as i32;
            spans.push((txt, x0, y0, x1, y1));
        }
        if spans.is_empty() {
            continue;
        }
        spans.sort_by_key(|s| s.1);
        // Split WinRT lines that span across wide horizontal gaps (multi-column / buttons)
        let mut cur_words: Vec<String> = Vec::new();
        let mut bx0 = 0i32;
        let mut by0 = 0i32;
        let mut bx1 = 0i32;
        let mut by1 = 0i32;
        for (txt, x0, y0, x1, y1) in spans {
            if cur_words.is_empty() {
                bx0 = x0;
                by0 = y0;
                bx1 = x1;
                by1 = y1;
                cur_words.push(txt);
                continue;
            }
            let cur_h = (by1 - by0).max(y1 - y0).max(12);
            let gap_x = x0 - bx1;
            let split_thresh = ((cur_h as f32) * 2.6).round() as i32;
            if gap_x > split_thresh.max(40) {
                out.push(OcrBlock {
                    text: cur_words.join(" "),
                    x: bx0,
                    y: by0,
                    w: (bx1 - bx0).max(1),
                    h: (by1 - by0).max(1),
                    line_count: 1,
                });
                cur_words.clear();
                bx0 = x0;
                by0 = y0;
                bx1 = x1;
                by1 = y1;
                cur_words.push(txt);
            } else {
                bx0 = bx0.min(x0);
                by0 = by0.min(y0);
                bx1 = bx1.max(x1);
                by1 = by1.max(y1);
                cur_words.push(txt);
            }
        }
        if !cur_words.is_empty() {
            out.push(OcrBlock {
                text: cur_words.join(" "),
                x: bx0,
                y: by0,
                w: (bx1 - bx0).max(1),
                h: (by1 - by0).max(1),
                line_count: 1,
            });
        }
    }
    out
}

fn recognize_tile_lines(rgb: &image::RgbImage, ox: i32, oy: i32, sx: f32, sy: f32) -> Vec<OcrBlock> {
    let rgba = image::DynamicImage::ImageRgb8(rgb.clone()).to_rgba8();
    let mut best_res = recognize_rgba(&rgba, true);
    let best_text = best_res.as_ref().map(ocr_result_text).unwrap_or_default();
    let mut best_score = score_ocr_text(&best_text);

    if best_text.is_empty() || looks_garbled_latin(&best_text) {
        for candidate_gray in [
            extract_white_text_mask(rgb, 1),
            binarize_crop_adaptive(rgb, 1),
        ] {
            let c_rgba = image::DynamicImage::ImageLuma8(candidate_gray).to_rgba8();
            if let Some(res) = recognize_rgba(&c_rgba, true) {
                let txt = ocr_result_text(&res);
                let sc = score_ocr_text(&txt);
                if !txt.is_empty() && sc > best_score {
                    best_score = sc;
                    best_res = Some(res);
                }
            }
        }
    }
    let Some(res) = best_res else {
        return Vec::new();
    };
    let mut lines = extract_line_blocks(&res, sx, sy);
    for b in &mut lines {
        b.x += ox;
        b.y += oy;
    }
    lines
}

pub fn ocr_file_lines(path: &PathBuf) -> Option<(Vec<OcrBlock>, u32, u32)> {
    let rgb = image::open(path).ok()?.to_rgb8();
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return None;
    }
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).min(4096);

    let lines = if ow > max_dim || oh > max_dim {
        // Preserve 1:1 native sharpness on 2K/4K full-page captures by tiling with
        // slight overlap instead of downscaling small body text into blur.
        let step = max_dim.saturating_sub(160).max(1200);
        let overlap = 80u32;
        let cols = ow.div_ceil(step);
        let rows = oh.div_ceil(step);
        let mut merged: Vec<OcrBlock> = Vec::new();
        for r in 0..rows {
            let ty = (r * step).saturating_sub(if r > 0 { overlap } else { 0 });
            let th = (oh - ty).min(max_dim);
            for c in 0..cols {
                let tx = (c * step).saturating_sub(if c > 0 { overlap } else { 0 });
                let tw = (ow - tx).min(max_dim);
                let tile = image::imageops::crop_imm(&rgb, tx, ty, tw, th).to_image();
                for cand in recognize_tile_lines(&tile, tx as i32, ty as i32, 1.0, 1.0) {
                    let dup = merged.iter().any(|existing| {
                        let ox = (existing.x + existing.w).min(cand.x + cand.w)
                            - existing.x.max(cand.x);
                        let oy = (existing.y + existing.h).min(cand.y + cand.h)
                            - existing.y.max(cand.y);
                        if ox <= 0 || oy <= 0 {
                            return false;
                        }
                        let min_area = (existing.w.max(1) as i64 * existing.h.max(1) as i64)
                            .min(cand.w.max(1) as i64 * cand.h.max(1) as i64)
                            .max(1);
                        (ox as i64 * oy as i64) * 100 >= min_area * 45
                    });
                    if !dup {
                        merged.push(cand);
                    }
                }
            }
        }
        merged
    } else if ow * 2 <= max_dim && oh * 2 <= max_dim && (ow < 1400 || oh < 600) {
        let up = image::imageops::resize(&rgb, ow * 2, oh * 2, image::imageops::FilterType::Lanczos3);
        let (rw, rh) = up.dimensions();
        recognize_tile_lines(&up, 0, 0, rw as f32 / ow as f32, rh as f32 / oh as f32)
    } else {
        recognize_tile_lines(&rgb, 0, 0, 1.0, 1.0)
    };

    if lines.is_empty() {
        None
    } else {
        Some((lines, ow, oh))
    }
}

const WIN_BOX_PAD: u32 = 16;

fn extract_boxes(res: &OcrResult, scale: i32, pad_px: u32) -> Option<Vec<OcrBox>> {
    let lines = res.Lines().ok()?;
    let sc = scale.max(1) as f32;
    let pad_f = pad_px as f32;
    let mut boxes = Vec::new();
    for i in 0..lines.Size().unwrap_or(0) {
        let Ok(line) = lines.GetAt(i) else { continue };
        let Ok(words) = line.Words() else { continue };
        for j in 0..words.Size().unwrap_or(0) {
            let Ok(word) = words.GetAt(j) else { continue };
            let Ok(rect) = word.BoundingRect() else {
                continue;
            };
            if rect.Width <= 0.0 || rect.Height <= 0.0 {
                continue;
            }
            let Ok(raw_text) = word.Text() else { continue };
            let raw_trimmed = raw_text.to_string().trim().to_string();
            if raw_trimmed.is_empty() {
                continue;
            }
            let cleaned = clean_word_token(&raw_trimmed);
            // Keep punctuation-only boxes intact so hit-testing sees geometric word boundaries
            // (e.g. "保存，取消" must not pair "存" and "取" across the comma).
            let stored_text = if cleaned.is_empty() {
                raw_trimmed
            } else {
                cleaned
            };
            let x0 = (rect.X - pad_f).max(0.0);
            let y0 = (rect.Y - pad_f).max(0.0);
            let x1 = (rect.X + rect.Width - pad_f).max(x0 + 1.0);
            let y1 = (rect.Y + rect.Height - pad_f).max(y0 + 1.0);
            let bx = (x0 / sc).floor() as i32;
            let by = (y0 / sc).floor() as i32;
            let bx2 = (x1 / sc).ceil() as i32;
            let by2 = (y1 / sc).ceil() as i32;
            let rw = (bx2 - bx).max(1);
            let rh = (by2 - by).max(1);
            if rh > 160 {
                continue;
            }
            boxes.push(OcrBox {
                text: stored_text,
                x: bx,
                y: by,
                w: rw,
                h: rh,
            });
        }
    }
    if boxes.is_empty() {
        None
    } else {
        Some(boxes)
    }
}

fn extract_filtered_box_sets(
    results: &[(OcrResult, bool)],
    scale: i32,
    pad_px: u32,
) -> Vec<Vec<OcrBox>> {
    let extracted: Vec<(Vec<OcrBox>, bool)> = results
        .iter()
        .filter_map(|(r, is_en_only)| {
            extract_boxes(r, scale, pad_px).map(|b| (b, *is_en_only))
        })
        .collect();

    // Collect actual CJK character bounding boxes from CJK-capable engines (after splitting
    // mixed CJK+Latin boxes so clean English sub-ranges are not treated as CJK).
    let mut cjk_boxes: Vec<OcrBox> = Vec::new();
    for (boxes, is_en_only) in &extracted {
        if !*is_en_only {
            for b in split_mixed_script_boxes(boxes) {
                if b.text.chars().any(is_cjk) {
                    cjk_boxes.push(b);
                }
            }
        }
    }

    extracted
        .into_iter()
        .filter_map(|(boxes, is_en_only)| {
            let filtered = if is_en_only {
                filter_en_boxes_overlapping_cjk(boxes, &cjk_boxes)
            } else {
                boxes
            };
            if filtered.is_empty() {
                None
            } else {
                Some(filtered)
            }
        })
        .collect()
}

pub fn ocr_boxes_from_rgb(rgb: &image::RgbImage, scale: u32) -> Vec<Vec<OcrBox>> {
    let scaled = if scale > 1 {
        image::imageops::resize(
            rgb,
            rgb.width() * scale,
            rgb.height() * scale,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        rgb.clone()
    };
    let padded = pad_border_rgb(&scaled, WIN_BOX_PAD);
    let rgba = image::DynamicImage::ImageRgb8(padded).to_rgba8();
    let sc = scale.max(1) as i32;
    let results = recognize_all_langs_rgba(&rgba);
    extract_filtered_box_sets(&results, sc, WIN_BOX_PAD)
}

pub fn ocr_boxes_from_rgb_en(rgb: &image::RgbImage, scale: u32) -> Vec<OcrBox> {
    let scaled = if scale > 1 {
        image::imageops::resize(
            rgb,
            rgb.width() * scale,
            rgb.height() * scale,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        rgb.clone()
    };
    let padded = pad_border_rgb(&scaled, WIN_BOX_PAD);
    let rgba = image::DynamicImage::ImageRgb8(padded).to_rgba8();
    let sc = scale.max(1) as i32;
    recognize_en_only_rgba(&rgba)
        .and_then(|r| extract_boxes(&r, sc, WIN_BOX_PAD))
        .unwrap_or_default()
}

pub fn ocr_boxes_from_gray(gray: &image::GrayImage, scale: i32) -> Vec<Vec<OcrBox>> {
    let padded = pad_white(gray, WIN_BOX_PAD);
    let rgba = image::DynamicImage::ImageLuma8(padded).to_rgba8();
    let sc = scale.max(1);
    let results = recognize_all_langs_rgba(&rgba);
    extract_filtered_box_sets(&results, sc, WIN_BOX_PAD)
}
