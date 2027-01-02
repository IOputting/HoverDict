//! PP-OCRv6 CTC text recognition preprocessing (dynamic mini-batch) and greedy decoding.

use image::{imageops, RgbImage};
use ort::value::Tensor;

use super::det::DetBox;
use super::runtime::RecEntry;

const REC_IMG_H: u32 = 48;
const REC_MAX_W: u32 = 2048;
const REC_BATCH_SIZE: usize = 8;
const REC_MIN_CONFIDENCE: f32 = 0.35;

pub(super) fn run_rec_batch(
    rec: &mut RecEntry,
    rgb: &RgbImage,
    boxes: &[DetBox],
) -> Result<Vec<(DetBox, String, f32)>, String> {
    if boxes.is_empty() {
        return Ok(Vec::new());
    }
    let (img_w, img_h) = rgb.dimensions();
    if img_w == 0 || img_h == 0 {
        return Ok(Vec::new());
    }

    // Sort crop indices by aspect ratio so mini-batches have minimal right-padding waste.
    let mut order: Vec<(usize, f32)> = boxes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let ratio = b.width().max(1) as f32 / b.height().max(1) as f32;
            (i, ratio)
        })
        .collect();
    order.sort_by(|a, b| a.1.total_cmp(&b.1));

    let mut decoded: Vec<Option<(String, f32)>> = vec![None; boxes.len()];

    for chunk in order.chunks(REC_BATCH_SIZE) {
        let batch_n = chunk.len();
        let mut crops: Vec<(usize, RgbImage, u32)> = Vec::with_capacity(batch_n);
        let mut max_w = 32u32;

        for &(orig_idx, _) in chunk {
            let b = boxes[orig_idx];
            let x0 = b.x0.clamp(0, img_w as i32 - 1) as u32;
            let y0 = b.y0.clamp(0, img_h as i32 - 1) as u32;
            let x1 = b.x1.clamp(x0 as i32 + 1, img_w as i32) as u32;
            let y1 = b.y1.clamp(y0 as i32 + 1, img_h as i32) as u32;
            let cw = (x1 - x0).max(1);
            let ch = (y1 - y0).max(1);
            let target_w = (((cw as f32 / ch as f32) * REC_IMG_H as f32).ceil() as u32)
                .clamp(8, REC_MAX_W);
            max_w = max_w.max(target_w);
            let sub = imageops::crop_imm(rgb, x0, y0, cw, ch).to_image();
            let resized = imageops::resize(&sub, target_w, REC_IMG_H, imageops::FilterType::Triangle);
            crops.push((orig_idx, resized, target_w));
        }

        let h_us = REC_IMG_H as usize;
        let w_us = max_w as usize;
        let plane = h_us * w_us;
        let sample_stride = 3 * plane;
        // Zero-padded right region corresponds to normalized 0.0 (pixel value 127.5).
        let mut input = vec![0.0f32; batch_n * sample_stride];

        for (bi, (_, resized, rw)) in crops.iter().enumerate() {
            let base = bi * sample_stride;
            let raw = resized.as_raw();
            let rw_us = *rw as usize;
            for y in 0..h_us {
                let src_row = y * rw_us * 3;
                let dst_row = y * w_us;
                for x in 0..rw_us {
                    let s = src_row + x * 3;
                    let d = dst_row + x;
                    // PP-OCRv6 Rec expects BGR channel order normalized to [-1.0, 1.0].
                    input[base + d] = (raw[s + 2] as f32) / 127.5 - 1.0;
                    input[base + plane + d] = (raw[s + 1] as f32) / 127.5 - 1.0;
                    input[base + 2 * plane + d] = (raw[s] as f32) / 127.5 - 1.0;
                }
            }
        }

        let tensor = Tensor::<f32>::from_array((
            [batch_n, 3usize, h_us, w_us],
            input.into_boxed_slice(),
        ))
        .map_err(|e| format!("构造 Rec 输入张量失败: {e}"))?;
        let outputs = rec
            .session
            .run(ort::inputs!["x" => tensor])
            .map_err(|e| format!("Rec 推理失败: {e}"))?;
        let (shape, probs) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("提取 Rec 输出张量失败: {e}"))?;

        if shape.len() != 3 {
            return Err(format!("未知的 Rec 输出维度: {:?}", shape));
        }
        let out_b = shape[0].max(0) as usize;
        let seq_len = shape[1].max(0) as usize;
        let num_classes = shape[2].max(0) as usize;
        if out_b < batch_n || seq_len == 0 || num_classes < 2 {
            continue;
        }
        let item_stride = seq_len * num_classes;
        if probs.len() < batch_n * item_stride {
            continue;
        }

        for (bi, &(orig_idx, _, rw)) in crops.iter().enumerate() {
            let slice = &probs[bi * item_stride..(bi + 1) * item_stride];
            // Bound CTC decoding to the sample's non-padded image width so right-padding
            // shared with a much wider line in the same batch cannot emit trailing artifacts.
            let valid_steps =
                (((rw as f32 / max_w.max(1) as f32) * seq_len as f32).ceil() as usize + 2)
                    .clamp(1, seq_len);
            let (text, conf) = ctc_greedy_decode(slice, valid_steps, num_classes, &rec.config.charset);
            let trimmed = text.trim();
            if !trimmed.is_empty() && conf >= REC_MIN_CONFIDENCE {
                decoded[orig_idx] = Some((trimmed.to_string(), conf));
            }
        }
    }

    let mut out = Vec::with_capacity(boxes.len());
    for (b, res_opt) in boxes.iter().copied().zip(decoded) {
        if let Some((text, conf)) = res_opt {
            out.push((b, text, conf));
        }
    }
    Ok(out)
}

pub(super) fn ctc_greedy_decode(
    logits: &[f32],
    seq_len: usize,
    num_classes: usize,
    charset: &[String],
) -> (String, f32) {
    let mut text = String::new();
    let mut prev_idx: usize = 0;
    let mut score_sum = 0.0f32;
    let mut score_cnt = 0usize;

    for t in 0..seq_len {
        let row = &logits[t * num_classes..(t + 1) * num_classes];
        let mut best_c = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (c, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_c = c;
            }
        }
        if best_c != 0 && best_c != prev_idx {
            let dict_idx = best_c - 1;
            if let Some(tok) = charset.get(dict_idx) {
                text.push_str(tok);
                score_sum += best_v;
                score_cnt += 1;
            }
        }
        prev_idx = best_c;
    }

    let conf = if score_cnt > 0 {
        score_sum / score_cnt as f32
    } else {
        0.0
    };
    (text, conf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctc_greedy_decode_collapses_repeats_and_skips_blanks() {
        let charset = vec!["H".into(), "i".into(), " ".into()];
        // num_classes = 4 (0=blank, 1='H', 2='i', 3=' ')
        // Timesteps: [H, H, blank, i, i] -> "Hi"
        let logits = vec![
            0.05, 0.90, 0.03, 0.02, // H
            0.05, 0.88, 0.05, 0.02, // H (repeat -> skipped)
            0.95, 0.02, 0.02, 0.01, // blank
            0.04, 0.02, 0.92, 0.02, // i
            0.03, 0.02, 0.91, 0.04, // i (repeat -> skipped)
        ];
        let (text, conf) = ctc_greedy_decode(&logits, 5, 4, &charset);
        assert_eq!(text, "Hi");
        assert!((conf - 0.91).abs() < 1e-4);
    }
}
