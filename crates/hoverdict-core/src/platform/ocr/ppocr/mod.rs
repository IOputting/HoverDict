//! Optional dynamically-loaded ONNX Runtime CPU + PP-OCRv6 (Tiny / Small) OCR backend.

mod det;
mod fragments;
pub(crate) use fragments::native_fragments;
pub mod formula;
mod manager;
mod rec;
mod runtime;

use image::RgbImage;

use super::blocks::OcrBlock;
use super::word_hit::{is_cjk, is_cjk_punct_char, split_mixed_script_boxes, OcrBox};

pub use manager::{
    cancel_active_download, cancel_component_download, cleanup_pending_deletes, delete_all_ppocr,
    delete_component, download_component, get_storage_status, has_active_downloads, is_pair_ready,
    OcrComponentStatus, OcrStorageStatus, COMP_MFD, COMP_ORT_RUNTIME,
};
pub use runtime::{has_loaded_sessions, set_immediate_unload, unload_all_sessions, unload_if_idle};

/// Run PP-OCRv6 detection + recognition on an in-memory screenshot and return line blocks
/// compatible with `group_lines_into_blocks`.
///
/// Recognition crops keep DBNet's full unclipped boxes for maximum CTC accuracy, while the
/// returned `OcrBlock` layout geometry is refined back to true ink bounds (clamped against
/// neighboring core boxes) so inflated unclip margins never collapse inter-line gaps.
pub fn recognize_line_blocks(
    rgb: &RgbImage,
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
) -> Result<Vec<OcrBlock>, String> {
    recognize_protected_lines_cancellable(rgb, det_model, rec_model, cpu_threads, &[], &|| false)
}

pub(super) fn recognize_protected_lines_cancellable(
    rgb: &RgbImage,
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
    regions: &[formula::Region],
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<OcrBlock>, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return Ok(Vec::new());
    }
    let started = std::time::Instant::now();
    let max_side = if ow.max(oh) > 1920 { 1920 } else { 1600 };
    runtime::with_session_pair_cancellable(
        det_model,
        rec_model,
        cpu_threads,
        is_cancelled,
        |det_entry, rec_entry| {
            let mut boxes = det::run_det(det_entry, rgb, max_side)?;
            if is_cancelled() {
                return Err("已取消".into());
            }
            if !regions.is_empty() {
                boxes = fragments::split_for_recognition(rgb, boxes, regions);
            }
            let det_count = boxes.len();
            if boxes.is_empty() {
                crate::core::log::info(
                    "ocr",
                    &format!(
                        "ppocr det={det_model} rec={rec_model} det_boxes=0 rec_lines=0 elapsed_ms={}",
                        started.elapsed().as_millis()
                    ),
                );
                return Ok(Vec::new());
            }
            let lines = rec::run_rec_batch_cancellable(rec_entry, rgb, &boxes, is_cancelled)?;
            if is_cancelled() {
                return Err("已取消".into());
            }
            let rec_count = lines.len();
            let refined = refine_ppocr_line_boxes(rgb, &lines);
            crate::core::log::info(
                "ocr",
                &format!(
                    "ppocr det={det_model} rec={rec_model} det_boxes={det_count} rec_lines={rec_count} elapsed_ms={}",
                    started.elapsed().as_millis()
                ),
            );
            Ok(lines
                .into_iter()
                .zip(refined)
                .map(|((_, text, _), (x, y, w, h))| OcrBlock {
                    text,
                    x,
                    y,
                    w: w.max(1),
                    h: h.max(1),
                    line_count: 1,
                    avg_line_h: h.max(1),
                })
                .collect())
        },
    )
}

/// Refine PP-OCR unclipped layout boxes back to true glyph ink bounds using DBNet core boxes
/// and neighbor midpoint clamping so unclip padding never merges distinct rows or absorbs
/// adjacent UI icon glyphs.
fn refine_ppocr_line_boxes(
    rgb: &RgbImage,
    lines: &[(det::DetBox, String, f32)],
) -> Vec<(i32, i32, i32, i32)> {
    let (iw, ih) = rgb.dimensions();
    if iw == 0 || ih == 0 || lines.is_empty() {
        return lines
            .iter()
            .map(|(b, _, _)| (b.x0, b.y0, b.width().max(1), b.height().max(1)))
            .collect();
    }
    let iw_i = iw as i32;
    let ih_i = ih as i32;

    lines
        .iter()
        .enumerate()
        .map(|(i, (b, _, _))| {
            let mut sx0 = b.x0.clamp(0, iw_i - 1);
            let mut sy0 = b.y0.clamp(0, ih_i - 1);
            let mut sx1 = b.x1.clamp(sx0 + 1, iw_i);
            let mut sy1 = b.y1.clamp(sy0 + 1, ih_i);

            // Clamp search region against neighboring DBNet core midpoints so an unclipped
            // margin can never pull in ink from a neighboring line or left-side icon glyph.
            for (j, (other, _, _)) in lines.iter().enumerate() {
                if i == j {
                    continue;
                }
                let x_ov = b.core_x1.min(other.core_x1) - b.core_x0.max(other.core_x0);
                if x_ov > 0 {
                    if other.core_y0 >= b.core_y1 - 2 {
                        let mid = ((b.core_y1 + other.core_y0) / 2).max(b.core_y1);
                        sy1 = sy1.min(mid);
                    } else if b.core_y0 >= other.core_y1 - 2 {
                        let mid = ((other.core_y1 + b.core_y0) / 2).min(b.core_y0);
                        sy0 = sy0.max(mid);
                    }
                }
                let y_ov = b.core_y1.min(other.core_y1) - b.core_y0.max(other.core_y0);
                if y_ov > 0 {
                    if other.core_x0 >= b.core_x1 - 2 {
                        let mid = ((b.core_x1 + other.core_x0) / 2).max(b.core_x1);
                        sx1 = sx1.min(mid);
                    } else if b.core_x0 >= other.core_x1 - 2 {
                        let mid = ((other.core_x1 + b.core_x0) / 2).min(b.core_x0);
                        sx0 = sx0.max(mid);
                    }
                }
            }

            sx0 = sx0.clamp(0, iw_i - 1);
            sy0 = sy0.clamp(0, ih_i - 1);
            sx1 = sx1.clamp(sx0 + 1, iw_i);
            sy1 = sy1.clamp(sy0 + 1, ih_i);

            let core_w = (b.core_x1 - b.core_x0).max(1);
            let core_h = (b.core_y1 - b.core_y0).max(1);
            let fallback = || {
                let pad_y = ((core_h as f32) * 0.22).round().clamp(2.0, 6.0) as i32;
                let pad_x = ((core_h as f32) * 0.15).round().clamp(2.0, 5.0) as i32;
                let fx0 = (b.core_x0 - pad_x).max(sx0).clamp(0, iw_i - 1);
                let fy0 = (b.core_y0 - pad_y).max(sy0).clamp(0, ih_i - 1);
                let fx1 = (b.core_x1 + pad_x).min(sx1).clamp(fx0 + 1, iw_i);
                let fy1 = (b.core_y1 + pad_y).min(sy1).clamp(fy0 + 1, ih_i);
                (fx0, fy0, (fx1 - fx0).max(1), (fy1 - fy0).max(1))
            };

            let bw = (sx1 - sx0) as usize;
            let bh = (sy1 - sy0) as usize;
            if bw < 4 || bh < 6 {
                return fallback();
            }

            // Sample 1px border outside the clamped search box to estimate background uniformity.
            // The search coordinates are already non-negative. Saturate at zero,
            // not i32::MIN, when the detection touches the left or top edge.
            let bx0 = (sx0 as u32).saturating_sub(1);
            let by0 = (sy0 as u32).saturating_sub(1);
            let bx1 = (sx1 as u32 + 1).min(iw);
            let by1 = (sy1 as u32 + 1).min(ih);
            let step_x = (bw / 24).max(1);
            let mut rs = Vec::new();
            let mut gs = Vec::new();
            let mut bs = Vec::new();
            for x in (bx0..bx1).step_by(step_x) {
                let p_top = rgb.get_pixel(x, by0).0;
                rs.push(p_top[0]);
                gs.push(p_top[1]);
                bs.push(p_top[2]);
                let p_bot = rgb.get_pixel(x, by1 - 1).0;
                rs.push(p_bot[0]);
                gs.push(p_bot[1]);
                bs.push(p_bot[2]);
            }
            for y in by0..by1 {
                let p_left = rgb.get_pixel(bx0, y).0;
                rs.push(p_left[0]);
                gs.push(p_left[1]);
                bs.push(p_left[2]);
                let p_right = rgb.get_pixel(bx1 - 1, y).0;
                rs.push(p_right[0]);
                gs.push(p_right[1]);
                bs.push(p_right[2]);
            }
            if rs.len() < 8 {
                return fallback();
            }
            rs.sort_unstable();
            gs.sort_unstable();
            bs.sort_unstable();
            let n = rs.len();
            let bg = [rs[n / 2], gs[n / 2], bs[n / 2]];
            let iqr = (rs[n * 3 / 4] - rs[n / 4])
                .max(gs[n * 3 / 4] - gs[n / 4])
                .max(bs[n * 3 / 4] - bs[n / 4]);
            if iqr > 22 {
                return fallback();
            }

            let is_ink = |p: [u8; 3]| -> bool {
                let dr = (p[0] as i16 - bg[0] as i16).abs();
                let dg = (p[1] as i16 - bg[1] as i16).abs();
                let db = (p[2] as i16 - bg[2] as i16).abs();
                dr.max(dg).max(db) >= 28
            };

            let sy0_u = sy0 as u32;
            let sy1_u = sy1 as u32;
            let sx0_u = sx0 as u32;
            let sx1_u = sx1 as u32;

            // Scan row ink presence across the clamped search box.
            let mut row_has_ink = vec![false; bh];
            for y in sy0_u..sy1_u {
                let ry = (y - sy0_u) as usize;
                for x in sx0_u..sx1_u {
                    if is_ink(rgb.get_pixel(x, y).0) {
                        row_has_ink[ry] = true;
                        break;
                    }
                }
            }

            // Seed from ink rows inside the DBNet core vertical span, then expand outward
            // stopping at 3 consecutive blank rows so adjacent lines can never bleed in.
            let cy0_rel = (b.core_y0.clamp(sy0, sy1 - 1) - sy0) as usize;
            let cy1_rel = (b.core_y1.clamp(sy0 + 1, sy1) - sy0) as usize;
            let mut seed_y0: Option<usize> = None;
            let mut seed_y1: usize = 0;
            for (ry, &has) in row_has_ink.iter().enumerate().take(cy1_rel).skip(cy0_rel) {
                if has {
                    if seed_y0.is_none() {
                        seed_y0 = Some(ry);
                    }
                    seed_y1 = ry + 1;
                }
            }
            let Some(mut iy0) = seed_y0 else {
                return fallback();
            };
            let mut iy1 = seed_y1;

            let max_blank_run = 2usize;
            let mut blank_run = 0usize;
            let mut ry = iy0;
            while ry > 0 {
                ry -= 1;
                if row_has_ink[ry] {
                    iy0 = ry;
                    blank_run = 0;
                } else {
                    blank_run += 1;
                    if blank_run > max_blank_run {
                        break;
                    }
                }
            }
            blank_run = 0;
            ry = iy1;
            while ry < bh {
                if row_has_ink[ry] {
                    iy1 = ry + 1;
                    blank_run = 0;
                } else {
                    blank_run += 1;
                    if blank_run > max_blank_run {
                        break;
                    }
                }
                ry += 1;
            }

            let ink_y0 = sy0_u + iy0 as u32;
            let ink_y1 = sy0_u + iy1 as u32;
            let ink_h = (ink_y1 - ink_y0) as i32;

            // Scan column ink presence within [ink_y0..ink_y1]. Trim detached left/right
            // islands outside the core horizontal span (e.g. undetected icon glyphs).
            let mut col_has_ink = vec![false; bw];
            for x in sx0_u..sx1_u {
                let cx = (x - sx0_u) as usize;
                for y in ink_y0..ink_y1 {
                    if is_ink(rgb.get_pixel(x, y).0) {
                        col_has_ink[cx] = true;
                        break;
                    }
                }
            }
            let core_x0_rel = ((b.core_x0 - 2).clamp(sx0, sx1 - 1) - sx0) as usize;
            let core_x1_rel = ((b.core_x1 + 2).clamp(sx0 + 1, sx1) - sx0) as usize;
            let max_col_gap = ((ink_h as f32) * 0.65).round().max(10.0) as usize;

            let mut ix0 = core_x0_rel;
            while ix0 < core_x1_rel && !col_has_ink[ix0] {
                ix0 += 1;
            }
            let mut ix1 = core_x1_rel;
            while ix1 > ix0 && !col_has_ink[ix1 - 1] {
                ix1 -= 1;
            }
            if ix0 >= ix1 {
                return fallback();
            }

            // Expand outward from core ink edges, stopping on a clear icon-sized blank gap.
            let mut gap = 0usize;
            let mut cx = ix0;
            while cx > 0 {
                cx -= 1;
                if col_has_ink[cx] {
                    ix0 = cx;
                    gap = 0;
                } else {
                    gap += 1;
                    if gap >= max_col_gap {
                        break;
                    }
                }
            }
            gap = 0;
            cx = ix1;
            while cx < bw {
                if col_has_ink[cx] {
                    ix1 = cx + 1;
                    gap = 0;
                } else {
                    gap += 1;
                    if gap >= max_col_gap {
                        break;
                    }
                }
                cx += 1;
            }

            let nx0 = sx0 + ix0 as i32;
            let ny0 = ink_y0 as i32;
            let nw = (ix1 - ix0) as i32;
            let nh = ink_h;

            if nh >= 6
                && nh <= b.height()
                && nw >= 4
                && nw * 100 >= core_w * 60
                && nh * 100 >= core_h * 60
            {
                (nx0, ny0, nw, nh)
            } else {
                fallback()
            }
        })
        .collect()
}

/// Run PP-OCRv6 on a screenshot and return plain joined text.
pub fn recognize_text(
    rgb: &RgbImage,
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
) -> Result<String, String> {
    recognize_text_cancellable(rgb, det_model, rec_model, cpu_threads, &|| false)
}

pub(super) fn recognize_text_cancellable(
    rgb: &RgbImage,
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, String> {
    let lines = recognize_protected_lines_cancellable(
        rgb,
        det_model,
        rec_model,
        cpu_threads,
        &[],
        is_cancelled,
    )?;
    if is_cancelled() {
        return Err("已取消".into());
    }
    let grouped = super::blocks::group_lines_into_blocks(lines);
    Ok(grouped
        .into_iter()
        .map(|b| b.text)
        .collect::<Vec<_>>()
        .join("\n"))
}

pub(super) struct PpocrHoverResult {
    pub boxes: Vec<OcrBox>,
    /// Refined `(x, y, w, h, conf)` per recognized line so hover hit-testing can gate
    /// early return on recognition confidence.
    pub line_confs: Vec<(i32, i32, i32, i32, f32)>,
}

/// Run PP-OCRv6 on a small hover crop and split recognized lines into word-level `OcrBox`es
/// suitable for HoverDict's cursor hit-test pipeline.
pub(super) fn recognize_hover_boxes(
    rgb: &RgbImage,
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<PpocrHoverResult, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return Ok(PpocrHoverResult {
            boxes: Vec::new(),
            line_confs: Vec::new(),
        });
    }
    runtime::with_session_pair_cancellable(
        det_model,
        rec_model,
        cpu_threads,
        is_cancelled,
        |det_entry, rec_entry| {
            let boxes = det::run_det(det_entry, rgb, 640)?;
            if is_cancelled() {
                return Err("已取消".into());
            }
            if boxes.is_empty() {
                return Ok(PpocrHoverResult {
                    boxes: Vec::new(),
                    line_confs: Vec::new(),
                });
            }
            let lines = rec::run_rec_batch_cancellable(rec_entry, rgb, &boxes, is_cancelled)?;
            if is_cancelled() {
                return Err("已取消".into());
            }
            let refined = refine_ppocr_line_boxes(rgb, &lines);
            let mut word_boxes: Vec<OcrBox> = Vec::with_capacity(lines.len() * 3);
            let mut line_confs: Vec<(i32, i32, i32, i32, f32)> = Vec::with_capacity(lines.len());
            for ((_, text, conf), (rx, ry, rw, rh)) in lines.into_iter().zip(refined) {
                let rw = rw.max(1);
                let rh = rh.max(1);
                line_confs.push((rx, ry, rw, rh, conf));
                split_line_to_word_boxes(&text, rx, ry, rw, rh, &mut word_boxes);
            }
            Ok(PpocrHoverResult {
                boxes: split_mixed_script_boxes(&word_boxes),
                line_confs,
            })
        },
    )
}

fn char_display_weight(c: char) -> f32 {
    if is_cjk(c) || is_cjk_punct_char(c) {
        1.8
    } else if c.is_whitespace()
        || matches!(
            c,
            'i' | 'l' | 'I' | '1' | 'j' | 't' | 'f' | 'r' | '.' | ',' | ':' | ';' | '!' | '|' | '\''
        )
    {
        0.55
    } else if matches!(c, 'm' | 'w' | 'M' | 'W' | '@' | '%') {
        1.35
    } else if c.is_ascii_uppercase() {
        1.15
    } else {
        1.0
    }
}

fn split_line_to_word_boxes(
    line: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    out: &mut Vec<OcrBox>,
) {
    let total_w: f32 = line.chars().map(char_display_weight).sum();
    if total_w <= 0.0 {
        return;
    }
    let mut acc_w = 0.0f32;
    let mut tok_start_w = 0.0f32;
    let mut tok = String::new();

    for ch in line.chars() {
        let cw = char_display_weight(ch);
        if ch.is_whitespace() {
            if !tok.is_empty() {
                let x0 = x + ((tok_start_w / total_w) * w as f32).floor() as i32;
                let x1 = x + ((acc_w / total_w) * w as f32).ceil() as i32;
                out.push(OcrBox {
                    text: std::mem::take(&mut tok),
                    x: x0,
                    y,
                    w: (x1 - x0).max(1),
                    h,
                });
            }
            acc_w += cw;
            tok_start_w = acc_w;
        } else {
            if tok.is_empty() {
                tok_start_w = acc_w;
            }
            tok.push(ch);
            acc_w += cw;
        }
    }
    if !tok.is_empty() {
        let x0 = x + ((tok_start_w / total_w) * w as f32).floor() as i32;
        let x1 = x + ((acc_w / total_w) * w as f32).ceil() as i32;
        out.push(OcrBox {
            text: tok,
            x: x0,
            y,
            w: (x1 - x0).max(1),
            h,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_line_to_word_boxes_distributes_horizontal_spans() {
        let mut out = Vec::new();
        split_line_to_word_boxes("Hello world", 10, 20, 110, 18, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].text, "Hello");
        assert_eq!(out[1].text, "world");
        assert_eq!(out[0].x, 10);
        assert!(out[1].x > out[0].x + out[0].w);
    }

    #[test]
    fn refine_ppocr_line_boxes_samples_only_inside_image_at_edges() {
        for (x0, y0) in [(0, 4), (4, 0), (0, 0), (8, 8)] {
            let mut img = RgbImage::from_pixel(24, 24, image::Rgb([255; 3]));
            let b = det::DetBox {
                x0,
                y0,
                x1: x0 + 16,
                y1: y0 + 16,
                core_x0: x0 + 3,
                core_y0: y0 + 4,
                core_x1: x0 + 13,
                core_y1: y0 + 12,
            };
            for y in b.core_y0..b.core_y1 {
                for x in b.core_x0..b.core_x1 {
                    img.put_pixel(x as u32, y as u32, image::Rgb([0; 3]));
                }
            }
            let refined = refine_ppocr_line_boxes(&img, &[(b, "edge".into(), 1.0)]);
            assert_eq!(refined, [(b.core_x0, b.core_y0, 10, 8)]);
        }
    }

    #[test]
    fn refine_ppocr_line_boxes_recovers_true_ink_and_separates_rows() {
        use image::Rgb;

        // Reproduce 03-original.png geometry (817x244):
        // Row 1: y=38..60 (h=22), light gray text RGB(113,113,122), icon x=42..61, text x=84..493
        // Row 2: y=81..102 (h=21), dark text RGB(10,10,12), icon x=45..59, text x=84..486
        // Row 3: y=123..144 (h=21), dark text RGB(10,10,12), icon x=42..61, text x=84..543
        let mut img = RgbImage::from_pixel(817, 244, Rgb([255, 255, 255]));
        let paint = |im: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, c: [u8; 3]| {
            for y in y0..y1 {
                for x in x0..x1 {
                    im.put_pixel(x, y, Rgb(c));
                }
            }
        };
        paint(&mut img, 42, 39, 61, 58, [160, 160, 168]);
        paint(&mut img, 84, 38, 493, 60, [113, 113, 122]);
        paint(&mut img, 45, 84, 59, 98, [60, 60, 68]);
        paint(&mut img, 84, 81, 486, 102, [10, 10, 12]);
        paint(&mut img, 42, 124, 61, 143, [140, 140, 148]);
        paint(&mut img, 84, 123, 543, 144, [10, 10, 12]);

        // Unclipped DBNet boxes inflate ~21px lines to ~35..39px and even touch the left icon column.
        let det_lines = vec![
            (
                det::DetBox {
                    x0: 56,
                    y0: 30,
                    x1: 505,
                    y1: 69,
                    core_x0: 88,
                    core_y0: 42,
                    core_x1: 490,
                    core_y1: 56,
                },
                "Inspect PDF page dimensions and rotations".into(),
                0.96,
            ),
            (
                det::DetBox {
                    x0: 72,
                    y0: 72,
                    x1: 498,
                    y1: 111,
                    core_x0: 88,
                    core_y0: 84,
                    core_x1: 483,
                    core_y1: 99,
                },
                "Extract and straighten all original diagrams".into(),
                0.96,
            ),
            (
                det::DetBox {
                    x0: 72,
                    y0: 114,
                    x1: 555,
                    y1: 153,
                    core_x0: 88,
                    core_y0: 126,
                    core_x1: 540,
                    core_y1: 141,
                },
                "Rebuild PDF with embedded diagrams and verify".into(),
                0.96,
            ),
        ];

        let refined = refine_ppocr_line_boxes(&img, &det_lines);
        assert_eq!(refined[0], (84, 38, 409, 22));
        assert_eq!(refined[1], (84, 81, 402, 21));
        assert_eq!(refined[2], (84, 123, 459, 21));

        // Verify the refined lines stay as 3 independent blocks through group_lines_into_blocks.
        let blocks: Vec<OcrBlock> = det_lines
            .into_iter()
            .zip(refined)
            .map(|((_, text, _), (x, y, w, h))| OcrBlock {
                text,
                x,
                y,
                w,
                h,
                line_count: 1,
                avg_line_h: h,
            })
            .collect();
        let grouped = super::super::blocks::group_lines_into_blocks(blocks);
        assert_eq!(grouped.len(), 3);
    }

    #[test]
    fn refine_ppocr_line_boxes_falls_back_tightly_on_textured_background() {
        use image::Rgb;
        let mut noisy = RgbImage::new(300, 120);
        for y in 0..120 {
            for x in 0..300 {
                let v = if (x + y) % 2 == 0 { 240 } else { 40 };
                noisy.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
        let det_lines = vec![(
            det::DetBox {
                x0: 20,
                y0: 10,
                x1: 220,
                y1: 60,
                core_x0: 36,
                core_y0: 28,
                core_x1: 204,
                core_y1: 42,
            },
            "Textured line".into(),
            0.9,
        )];
        let refined = refine_ppocr_line_boxes(&noisy, &det_lines);
        let (_, _, _, h) = refined[0];
        // Core height is 14 -> fallback pads ±3px => 20px (never keeps inflated 50px box)
        assert!((18..=22).contains(&h), "unexpected height {h}");
    }
}
