//! Windows.Media.Ocr line-block tiling and hover word-box extraction.

use windows::Media::Ocr::{OcrEngine, OcrResult};

use super::super::super::blocks::{
    build_line_blocks_from_spans, filter_dense_graphic_words, WordSpan,
};
use super::super::super::preprocess::{
    binarize_crop_adaptive, extract_white_text_mask, gray_has_ink, pad_border_rgb, pad_white,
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

fn extract_line_spans(res: &OcrResult, scale_x: f32, scale_y: f32) -> (Vec<WordSpan>, bool) {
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
    (kept, filtered_all)
}

fn recognize_tile_spans(
    rgb: &image::RgbImage,
    ox: i32,
    oy: i32,
    sx: f32,
    sy: f32,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> (Vec<WordSpan>, bool) {
    if is_cancelled() {
        return (Vec::new(), false);
    }
    let Some(_com) = crate::platform::ComApartment::enter() else {
        return (Vec::new(), false);
    };
    let mut best_res = recognize_rgb(rgb);
    let mut best_text = best_res.as_ref().map(ocr_result_text).unwrap_or_default();
    let mut best_score = score_ocr_text(&best_text);

    if (best_text.is_empty() || looks_garbled_latin(&best_text)) && !is_cancelled() {
        let white_mask = extract_white_text_mask(rgb, 1);
        if gray_has_ink(&white_mask) && !is_cancelled() {
            if let Some(res) = recognize_gray(&white_mask) {
                let txt = ocr_result_text(&res);
                let sc = score_ocr_text(&txt);
                if !txt.is_empty() && sc > best_score {
                    best_score = sc;
                    best_text = txt;
                    best_res = Some(res);
                }
            }
        }
        if (best_text.is_empty() || looks_garbled_latin(&best_text)) && !is_cancelled() {
            let adapt = binarize_crop_adaptive(rgb, 1);
            if gray_has_ink(&adapt) && adapt.as_raw() != white_mask.as_raw() && !is_cancelled() {
                if let Some(res) = recognize_gray(&adapt) {
                    let txt = ocr_result_text(&res);
                    let sc = score_ocr_text(&txt);
                    if !txt.is_empty() && sc > best_score {
                        best_res = Some(res);
                    }
                }
            }
        }
    }
    if is_cancelled() {
        return (Vec::new(), false);
    }
    let Some(res) = best_res else {
        return (Vec::new(), false);
    };
    let (mut spans, filtered_all) = extract_line_spans(&res, sx, sy);
    for s in &mut spans {
        s.x0 += ox;
        s.x1 += ox;
        s.y0 += oy;
        s.y1 += oy;
    }
    (spans, filtered_all)
}

pub(super) fn recognize_tile_lines(
    rgb: &image::RgbImage,
    ox: i32,
    oy: i32,
    sx: f32,
    sy: f32,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> (Vec<OcrBlock>, bool) {
    let (spans, filtered_all) = recognize_tile_spans(rgb, ox, oy, sx, sy, is_cancelled);
    let lines = build_line_blocks_from_spans(spans);
    (lines, filtered_all)
}

#[derive(Clone, Copy, Debug)]
struct TileBounds {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn span_interior_seam_clearance(
    s: &WordSpan,
    tile: TileBounds,
    img_w: i32,
    img_h: i32,
) -> (bool, i32) {
    let mut clipped = false;
    let mut min_clear = i32::MAX;
    if tile.x > 0 {
        let d = s.x0 - tile.x;
        min_clear = min_clear.min(d);
        if d <= 3 {
            clipped = true;
        }
    }
    if tile.x + tile.w < img_w {
        let d = (tile.x + tile.w) - s.x1;
        min_clear = min_clear.min(d);
        if d <= 3 {
            clipped = true;
        }
    }
    if tile.y > 0 {
        let d = s.y0 - tile.y;
        min_clear = min_clear.min(d);
        if d <= 3 {
            clipped = true;
        }
    }
    if tile.y + tile.h < img_h {
        let d = (tile.y + tile.h) - s.y1;
        min_clear = min_clear.min(d);
        if d <= 3 {
            clipped = true;
        }
    }
    (clipped, min_clear)
}

/// Merge word spans from overlapping tiles while preferring unclipped, higher-scored spans
/// away from interior tile seams, and unifying lines that straddle a vertical tile seam.
fn merge_tiled_word_spans(
    tiles: Vec<(TileBounds, Vec<WordSpan>)>,
    img_w: i32,
    img_h: i32,
) -> Vec<OcrBlock> {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    struct SpanQuality(bool, i32, usize, i64, i32);

    struct KeptSpan {
        span: WordSpan,
        tile_idx: usize,
        quality: SpanQuality,
    }

    let mut kept: Vec<KeptSpan> = Vec::new();
    for (tile_idx, (bounds, spans)) in tiles.into_iter().enumerate() {
        let line_base = tile_idx * 100_000;
        for mut span in spans {
            span.line_id += line_base;
            let (clipped, clearance) = span_interior_seam_clearance(&span, bounds, img_w, img_h);
            let w = (span.x1 - span.x0).max(1) as i64;
            let h = (span.y1 - span.y0).max(1) as i64;
            let quality = SpanQuality(
                !clipped,
                score_ocr_text(&span.text),
                span.text.chars().count(),
                w * h,
                clearance,
            );
            let mut overlapping: Vec<usize> = Vec::new();
            let mut beats_all = true;
            for (idx, ex) in kept.iter().enumerate() {
                let ox = ex.span.x1.min(span.x1) - ex.span.x0.max(span.x0);
                let oy = ex.span.y1.min(span.y1) - ex.span.y0.max(span.y0);
                if ox <= 0 || oy <= 0 {
                    continue;
                }
                let ex_area =
                    (ex.span.x1 - ex.span.x0).max(1) as i64 * (ex.span.y1 - ex.span.y0).max(1) as i64;
                let min_area = ex_area.min(w * h).max(1);
                if (ox as i64 * oy as i64) * 100 >= min_area * 40 {
                    if quality <= ex.quality {
                        beats_all = false;
                        break;
                    }
                    overlapping.push(idx);
                }
            }
            if !beats_all {
                continue;
            }
            for idx in overlapping.into_iter().rev() {
                kept.swap_remove(idx);
            }
            kept.push(KeptSpan {
                span,
                tile_idx,
                quality,
            });
        }
    }

    if kept.is_empty() {
        return Vec::new();
    }

    // Unify `line_id`s within each tile and across adjacent tiles on the same visual row.
    let n = kept.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    fn uf_union(parent: &mut [usize], a: usize, b: usize) {
        let ra = uf_find(parent, a);
        let rb = uf_find(parent, b);
        if ra != rb {
            parent[rb] = ra;
        }
    }

    let mut by_line: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (idx, item) in kept.iter().enumerate() {
        if let Some(&first) = by_line.get(&item.span.line_id) {
            uf_union(&mut parent, first, idx);
        } else {
            by_line.insert(item.span.line_id, idx);
        }
    }

    for i in 0..n {
        for j in (i + 1)..n {
            if kept[i].tile_idx == kept[j].tile_idx {
                continue;
            }
            let a = &kept[i].span;
            let b = &kept[j].span;
            let y_ov = a.y1.min(b.y1) - a.y0.max(b.y0);
            let min_h = (a.y1 - a.y0).min(b.y1 - b.y0).max(1);
            if y_ov * 100 < min_h * 55 {
                continue;
            }
            let (left, right) = if a.x0 <= b.x0 { (a, b) } else { (b, a) };
            let gap_x = right.x0 - left.x1;
            let max_gap = (min_h * 2).max(24);
            let min_gap = -(min_h / 2).max(4);
            if gap_x >= min_gap && gap_x <= max_gap {
                uf_union(&mut parent, i, j);
            }
        }
    }

    let spans: Vec<WordSpan> = kept
        .into_iter()
        .enumerate()
        .map(|(i, mut item)| {
            item.span.line_id = uf_find(&mut parent, i);
            item.span
        })
        .collect();
    build_line_blocks_from_spans(spans)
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

pub fn ocr_rgb_lines_cancellable(
    rgb: &image::RgbImage,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> WinOcrLinesOutcome {
    if is_cancelled() {
        return WinOcrLinesOutcome::Empty;
    }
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
        let tile_results: Vec<(TileBounds, Vec<WordSpan>, bool)> = if tile_specs.len() <= 1 {
            tile_specs
                .into_iter()
                .map(|(tx, ty, tw, th)| {
                    if is_cancelled() {
                        return (
                            TileBounds {
                                x: tx as i32,
                                y: ty as i32,
                                w: tw as i32,
                                h: th as i32,
                            },
                            Vec::new(),
                            false,
                        );
                    }
                    let tile = image::imageops::crop_imm(rgb, tx, ty, tw, th).to_image();
                    let (spans, filtered) =
                        recognize_tile_spans(&tile, tx as i32, ty as i32, 1.0, 1.0, is_cancelled);
                    (
                        TileBounds {
                            x: tx as i32,
                            y: ty as i32,
                            w: tw as i32,
                            h: th as i32,
                        },
                        spans,
                        filtered,
                    )
                })
                .collect()
        } else {
            // Run independent tiles concurrently (up to 4 at a time) and merge seam-aware spans.
            let mut all_res = Vec::with_capacity(tile_specs.len());
            for chunk in tile_specs.chunks(4) {
                if is_cancelled() {
                    return WinOcrLinesOutcome::Empty;
                }
                let chunk_res: Vec<(TileBounds, Vec<WordSpan>, bool)> = std::thread::scope(|s| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|&(tx, ty, tw, th)| {
                            s.spawn(move || {
                                if is_cancelled() {
                                    return (
                                        TileBounds {
                                            x: tx as i32,
                                            y: ty as i32,
                                            w: tw as i32,
                                            h: th as i32,
                                        },
                                        Vec::new(),
                                        false,
                                    );
                                }
                                let tile =
                                    image::imageops::crop_imm(rgb, tx, ty, tw, th).to_image();
                                let (spans, filtered) = recognize_tile_spans(
                                    &tile,
                                    tx as i32,
                                    ty as i32,
                                    1.0,
                                    1.0,
                                    is_cancelled,
                                );
                                (
                                    TileBounds {
                                        x: tx as i32,
                                        y: ty as i32,
                                        w: tw as i32,
                                        h: th as i32,
                                    },
                                    spans,
                                    filtered,
                                )
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| {
                                (
                                    TileBounds { x: 0, y: 0, w: 0, h: 0 },
                                    Vec::new(),
                                    false,
                                )
                            })
                        })
                        .collect()
                });
                all_res.extend(chunk_res);
            }
            all_res
        };
        if is_cancelled() {
            return WinOcrLinesOutcome::Empty;
        }
        let mut any_filtered_all = false;
        let mut tile_spans = Vec::with_capacity(tile_results.len());
        for (bounds, spans, tile_filtered_all) in tile_results {
            if tile_filtered_all {
                any_filtered_all = true;
            }
            tile_spans.push((bounds, spans));
        }
        let merged = merge_tiled_word_spans(tile_spans, ow as i32, oh as i32);
        (merged, any_filtered_all)
    } else {
        let can_double = ow * 2 <= max_dim && oh * 2 <= max_dim && (ow < 1400 || oh < 600);
        screenshot::recognize_lines_adaptive(rgb, can_double, is_cancelled)
    };

    if is_cancelled() {
        return WinOcrLinesOutcome::Empty;
    }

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
            // Keep punctuation-only boxes AND CJK boxes containing punctuation intact so
            // `split_mixed_script_boxes` preserves exact geometric punctuation boundaries
            // (e.g. "保存，" or "保存，取消" must not stretch CJK across the comma).
            let stored_text = if cleaned.is_empty() || raw_trimmed.chars().any(is_cjk) {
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
    use super::{compute_axis_tiles, merge_tiled_word_spans, TileBounds, WordSpan};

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

    #[test]
    fn seam_aware_tile_merge_prefers_unclipped_spans_and_joins_straddling_lines() {
        let left_tile = TileBounds { x: 0, y: 0, w: 2600, h: 1000 };
        let right_tile = TileBounds { x: 2520, y: 0, w: 1320, h: 1000 };

        // Clipped prefix "Sett" touching left_tile right edge (x1=2600) vs full "Settings" in right_tile,
        // plus a long line straddling the vertical seam.
        let left_spans = vec![
            WordSpan { text: "Sett".into(), x0: 2550, y0: 100, x1: 2600, y1: 120, line_id: 0 },
            WordSpan { text: "Hello".into(), x0: 2450, y0: 200, x1: 2510, y1: 220, line_id: 1 },
            WordSpan { text: "world".into(), x0: 2525, y0: 200, x1: 2595, y1: 220, line_id: 1 },
        ];
        let right_spans = vec![
            WordSpan { text: "Settings".into(), x0: 2550, y0: 100, x1: 2660, y1: 120, line_id: 0 },
            WordSpan { text: "world".into(), x0: 2525, y0: 200, x1: 2595, y1: 220, line_id: 1 },
            WordSpan { text: "today".into(), x0: 2605, y0: 200, x1: 2675, y1: 220, line_id: 1 },
        ];

        for reversed in [false, true] {
            let tiles = if reversed {
                vec![(right_tile, right_spans.clone()), (left_tile, left_spans.clone())]
            } else {
                vec![(left_tile, left_spans.clone()), (right_tile, right_spans.clone())]
            };
            let mut blocks = merge_tiled_word_spans(tiles, 3840, 1000);
            blocks.sort_by_key(|b| b.y);
            assert_eq!(blocks.len(), 2, "reversed={reversed} blocks={blocks:?}");
            assert_eq!(blocks[0].text, "Settings");
            assert_eq!(blocks[1].text, "Hello world today");
        }
    }
}
