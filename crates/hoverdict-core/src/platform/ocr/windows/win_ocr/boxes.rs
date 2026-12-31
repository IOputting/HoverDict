//! Windows.Media.Ocr line-block tiling and hover word-box extraction.

use windows::Media::Ocr::{OcrEngine, OcrResult};

use super::super::super::blocks::{
    build_line_blocks_from_spans, filter_dense_graphic_words, WordSpan,
};
use super::super::super::preprocess::{
    binarize_crop_adaptive, extract_white_text_mask, pad_border_rgb, pad_white,
};
use super::super::super::word_hit::{
    clean_word_token, filter_en_boxes_overlapping_cjk, is_cjk, split_mixed_script_boxes, OcrBox,
};
use super::super::super::text_score::clean_cjk_punctuation_spaces;
use super::super::super::{looks_garbled_latin, score_ocr_text, OcrBlock};
use super::{
    ocr_result_text, recognize_all_langs_gray, recognize_all_langs_rgb, recognize_en_only_rgb,
    recognize_gray, recognize_rgb, screenshot,
};

pub enum WinOcrLinesOutcome {
    Lines(Vec<OcrBlock>, u32, u32),
    FilteredGraphicOnly,
    Empty,
}

fn extract_line_blocks(res: &OcrResult, scale_x: f32, scale_y: f32) -> (Vec<OcrBlock>, bool) {
    let Ok(lines) = res.Lines() else {
        return (Vec::new(), false);
    };
    let mut spans: Vec<WordSpan> = Vec::new();
    for i in 0..lines.Size().unwrap_or(0) {
        let Ok(line) = lines.GetAt(i) else { continue };
        let Ok(words) = line.Words() else { continue };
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
            spans.push(WordSpan {
                text: txt,
                x0,
                y0,
                x1,
                y1,
                line_id: i as usize,
            });
        }
    }
    if spans.is_empty() {
        return (Vec::new(), false);
    }
    let (kept, filtered_any) = filter_dense_graphic_words(spans);
    let filtered_all = filtered_any && kept.is_empty();
    let blocks = build_line_blocks_from_spans(kept);
    (blocks, filtered_all)
}

pub(super) fn recognize_tile_lines(
    rgb: &image::RgbImage,
    ox: i32,
    oy: i32,
    sx: f32,
    sy: f32,
) -> (Vec<OcrBlock>, bool) {
    let Some(_com) = crate::platform::ComApartment::enter() else {
        return (Vec::new(), false);
    };
    let mut best_res = recognize_rgb(rgb);
    let best_text = best_res.as_ref().map(ocr_result_text).unwrap_or_default();
    let mut best_score = score_ocr_text(&best_text);

    if best_text.is_empty() || looks_garbled_latin(&best_text) {
        for candidate_gray in [
            extract_white_text_mask(rgb, 1),
            binarize_crop_adaptive(rgb, 1),
        ] {
            if let Some(res) = recognize_gray(&candidate_gray) {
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
        return (Vec::new(), false);
    };
    let (mut lines, filtered_all) = extract_line_blocks(&res, sx, sy);
    for b in &mut lines {
        b.x += ox;
        b.y += oy;
    }
    (lines, filtered_all)
}

/// Compute non-redundant `(start, len)` spans along one image axis.
/// Axes that already fit within `max_dim` produce a single full span without splitting,
/// and tiling stops immediately once the trailing edge `dim` is covered.
fn compute_axis_tiles(dim: u32, max_dim: u32, overlap: u32) -> Vec<(u32, u32)> {
    if dim == 0 || max_dim == 0 {
        return Vec::new();
    }
    if dim <= max_dim {
        return vec![(0, dim)];
    }
    let eff_overlap = overlap.min(max_dim / 2);
    let mut out = Vec::new();
    let mut start = 0u32;
    loop {
        let len = (dim - start).min(max_dim);
        out.push((start, len));
        if start + len >= dim {
            break;
        }
        let next = (start + len).saturating_sub(eff_overlap);
        start = next.max(start + 1);
    }
    out
}

pub fn ocr_rgb_lines(rgb: &image::RgbImage) -> WinOcrLinesOutcome {
    let Some(_com) = crate::platform::ComApartment::enter() else {
        return WinOcrLinesOutcome::Empty;
    };
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return WinOcrLinesOutcome::Empty;
    }
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).min(4096);

    let (lines, filtered_graphic_only) = if ow > max_dim || oh > max_dim {
        // Preserve 1:1 native sharpness on 2K/4K full-page captures by tiling only the
        // oversized axis/axes with slight overlap instead of downscaling small body text.
        let overlap = 80u32;
        let x_tiles = compute_axis_tiles(ow, max_dim, overlap);
        let y_tiles = compute_axis_tiles(oh, max_dim, overlap);
        let mut tile_specs: Vec<(u32, u32, u32, u32)> =
            Vec::with_capacity(x_tiles.len() * y_tiles.len());
        for &(ty, th) in &y_tiles {
            for &(tx, tw) in &x_tiles {
                tile_specs.push((tx, ty, tw, th));
            }
        }
        let tile_results: Vec<(Vec<OcrBlock>, bool)> = if tile_specs.len() <= 1 {
            tile_specs
                .into_iter()
                .map(|(tx, ty, tw, th)| {
                    let tile = image::imageops::crop_imm(rgb, tx, ty, tw, th).to_image();
                    recognize_tile_lines(&tile, tx as i32, ty as i32, 1.0, 1.0)
                })
                .collect()
        } else {
            // Run independent tiles concurrently (up to 4 at a time) and merge in deterministic order.
            let mut all_res = Vec::with_capacity(tile_specs.len());
            for chunk in tile_specs.chunks(4) {
                let chunk_res: Vec<(Vec<OcrBlock>, bool)> = std::thread::scope(|s| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|&(tx, ty, tw, th)| {
                            s.spawn(move || {
                                let tile =
                                    image::imageops::crop_imm(rgb, tx, ty, tw, th).to_image();
                                recognize_tile_lines(&tile, tx as i32, ty as i32, 1.0, 1.0)
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| h.join().unwrap_or_else(|_| (Vec::new(), false)))
                        .collect()
                });
                all_res.extend(chunk_res);
            }
            all_res
        };
        let mut merged: Vec<OcrBlock> = Vec::new();
        let mut any_filtered_all = false;
        for (tile_lines, tile_filtered_all) in tile_results {
            if tile_filtered_all {
                any_filtered_all = true;
            }
            for cand in tile_lines {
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
        (merged, any_filtered_all)
    } else {
        let can_double = ow * 2 <= max_dim && oh * 2 <= max_dim && (ow < 1400 || oh < 600);
        screenshot::recognize_lines_adaptive(rgb, can_double)
    };

    let lines: Vec<OcrBlock> = lines
        .into_iter()
        .map(|mut b| {
            b.text = clean_cjk_punctuation_spaces(&b.text);
            b
        })
        .collect();

    if !lines.is_empty() {
        WinOcrLinesOutcome::Lines(lines, ow, oh)
    } else if filtered_graphic_only {
        WinOcrLinesOutcome::FilteredGraphicOnly
    } else {
        WinOcrLinesOutcome::Empty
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
    let Some(_com) = crate::platform::ComApartment::enter() else {
        return Vec::new();
    };
    let owned_scaled;
    let src = if scale > 1 {
        owned_scaled = image::imageops::resize(
            rgb,
            rgb.width() * scale,
            rgb.height() * scale,
            image::imageops::FilterType::Triangle,
        );
        &owned_scaled
    } else {
        rgb
    };
    let padded = pad_border_rgb(src, WIN_BOX_PAD);
    let sc = scale.max(1) as i32;
    let results = recognize_all_langs_rgb(&padded);
    extract_filtered_box_sets(&results, sc, WIN_BOX_PAD)
}

pub fn ocr_boxes_from_rgb_en(rgb: &image::RgbImage, scale: u32) -> Vec<OcrBox> {
    let Some(_com) = crate::platform::ComApartment::enter() else {
        return Vec::new();
    };
    let owned_scaled;
    let src = if scale > 1 {
        owned_scaled = image::imageops::resize(
            rgb,
            rgb.width() * scale,
            rgb.height() * scale,
            image::imageops::FilterType::Triangle,
        );
        &owned_scaled
    } else {
        rgb
    };
    let padded = pad_border_rgb(src, WIN_BOX_PAD);
    let sc = scale.max(1) as i32;
    recognize_en_only_rgb(&padded)
        .and_then(|r| extract_boxes(&r, sc, WIN_BOX_PAD))
        .unwrap_or_default()
}

pub fn ocr_boxes_from_gray(gray: &image::GrayImage, scale: i32) -> Vec<Vec<OcrBox>> {
    let Some(_com) = crate::platform::ComApartment::enter() else {
        return Vec::new();
    };
    let padded = pad_white(gray, WIN_BOX_PAD);
    let sc = scale.max(1);
    let results = recognize_all_langs_gray(&padded);
    extract_filtered_box_sets(&results, sc, WIN_BOX_PAD)
}

#[cfg(test)]
mod tests {
    use super::compute_axis_tiles;

    #[test]
    fn axis_tiling_does_not_split_fitting_axis_or_emit_redundant_tail() {
        assert_eq!(compute_axis_tiles(2600, 2600, 80), vec![(0, 2600)]);
        assert_eq!(compute_axis_tiles(2160, 2600, 80), vec![(0, 2160)]);
        assert_eq!(
            compute_axis_tiles(3840, 2600, 80),
            vec![(0, 2600), (2520, 1320)]
        );
        assert_eq!(
            compute_axis_tiles(2610, 2600, 80),
            vec![(0, 2600), (2520, 90)]
        );
    }
}
