//! Optional dynamically-loaded ONNX Runtime CPU + PP-OCRv6 (Tiny / Small) OCR backend.

mod det;
mod manager;
mod rec;
mod runtime;

use image::RgbImage;

use super::blocks::OcrBlock;
use super::word_hit::{is_cjk, split_mixed_script_boxes, OcrBox};

pub use manager::{
    cancel_active_download, cancel_component_download, cleanup_pending_deletes, delete_all_ppocr,
    delete_component, download_component, get_storage_status, has_active_downloads,
    is_model_installed, is_pair_ready, is_runtime_installed, OcrComponentStatus, OcrStorageStatus,
    COMP_ORT_RUNTIME,
};
pub use runtime::{unload_all_sessions, unload_if_idle};

/// Run PP-OCRv6 detection + recognition on an in-memory screenshot and return line blocks
/// compatible with `group_lines_into_blocks`.
pub fn recognize_line_blocks(
    rgb: &RgbImage,
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
) -> Result<Vec<OcrBlock>, String> {
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return Ok(Vec::new());
    }
    let max_side = if ow.max(oh) > 1920 { 1600 } else { 1280 };
    runtime::with_session_pair(det_model, rec_model, cpu_threads, |det_entry, rec_entry| {
        let boxes = det::run_det(det_entry, rgb, max_side)?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }
        let lines = rec::run_rec_batch(rec_entry, rgb, &boxes)?;
        Ok(lines
            .into_iter()
            .map(|(b, text, _)| OcrBlock {
                text,
                x: b.x0,
                y: b.y0,
                w: b.width().max(1),
                h: b.height().max(1),
                line_count: 1,
            })
            .collect())
    })
}

/// Run PP-OCRv6 on a screenshot and return plain joined text.
pub fn recognize_text(
    rgb: &RgbImage,
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
) -> Result<String, String> {
    let lines = recognize_line_blocks(rgb, det_model, rec_model, cpu_threads)?;
    let grouped = super::blocks::group_lines_into_blocks(lines);
    Ok(grouped
        .into_iter()
        .map(|b| b.text)
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Run PP-OCRv6 on a small hover crop and split recognized lines into word-level `OcrBox`es
/// suitable for HoverDict's cursor hit-test pipeline.
pub(super) fn recognize_hover_boxes(
    rgb: &RgbImage,
    det_model: &str,
    rec_model: &str,
    cpu_threads: u32,
) -> Result<Vec<OcrBox>, String> {
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return Ok(Vec::new());
    }
    runtime::with_session_pair(det_model, rec_model, cpu_threads, |det_entry, rec_entry| {
        let boxes = det::run_det(det_entry, rgb, 640)?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }
        let lines = rec::run_rec_batch(rec_entry, rgb, &boxes)?;
        let mut word_boxes: Vec<OcrBox> = Vec::with_capacity(lines.len() * 3);
        for (b, text, _) in lines {
            split_line_to_word_boxes(&text, b.x0, b.y0, b.width().max(1), b.height().max(1), &mut word_boxes);
        }
        Ok(split_mixed_script_boxes(&word_boxes))
    })
}

fn char_display_weight(c: char) -> f32 {
    if is_cjk(c) {
        1.8
    } else if c.is_whitespace() {
        0.55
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
}
