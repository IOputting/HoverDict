//! PP-OCRv6 DBNet text detection preprocessing and pure-Rust postprocessing.

use image::{imageops, RgbImage};
use ort::value::Tensor;

use super::runtime::{DetConfig, DetEntry};

#[derive(Debug, Clone, Copy)]
pub(super) struct DetBox {
    /// Unclipped bounding box (safe margin for Rec cropping).
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    /// Pre-unclip DBNet core probability-map bounding box (used for layout ink refinement).
    pub core_x0: i32,
    pub core_y0: i32,
    pub core_x1: i32,
    pub core_y1: i32,
}

impl DetBox {
    pub(super) fn width(self) -> i32 {
        (self.x1 - self.x0).max(0)
    }

    pub(super) fn height(self) -> i32 {
        (self.y1 - self.y0).max(0)
    }
}

/// Outer border padding (in detector-input pixels) added on all 4 sides before 32-alignment
/// so characters touching the top/left/right/bottom edge of a screenshot are never clipped
/// by DBNet's convolutional receptive field (matches OverTranslate's DetectorPadding = 8).
const DET_OUTER_PAD: u32 = 8;

/// Compute aspect-ratio-preserving `(scaled_w, scaled_h, pad_w, pad_h, outer_pad)` so:
/// 1. Narrow strips (e.g. 320x46 tooltips) are never squashed non-uniformly.
/// 2. An 8px border-replicated outer margin surrounds all 4 sides before aligning to 32-multiples.
pub(super) fn compute_det_pad_layout(
    w: u32,
    h: u32,
    max_side_len: u32,
) -> (u32, u32, u32, u32, u32) {
    let max_side = (max_side_len.max(64) / 32).max(2) * 32;
    let wf = w.max(1) as f32;
    let hf = h.max(1) as f32;
    let ratio = if wf.max(hf) > max_side as f32 {
        max_side as f32 / wf.max(hf)
    } else {
        1.0
    };
    let scaled_w = ((wf * ratio).round() as u32).clamp(1, max_side);
    let scaled_h = ((hf * ratio).round() as u32).clamp(1, max_side);
    let pad = DET_OUTER_PAD;
    let pad_w = (scaled_w + 2 * pad).div_ceil(32).max(1) * 32;
    let pad_h = (scaled_h + 2 * pad).div_ceil(32).max(1) * 32;
    (scaled_w, scaled_h, pad_w, pad_h, pad)
}

pub(super) fn run_det(
    det: &mut DetEntry,
    rgb: &RgbImage,
    max_side_len: u32,
) -> Result<Vec<DetBox>, String> {
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return Ok(Vec::new());
    }
    let (scaled_w, scaled_h, pad_w, pad_h, outer_pad) =
        compute_det_pad_layout(ow, oh, max_side_len);
    let resized_owned;
    let img = if scaled_w == ow && scaled_h == oh {
        rgb
    } else {
        resized_owned = imageops::resize(rgb, scaled_w, scaled_h, imageops::FilterType::Triangle);
        &resized_owned
    };

    let pw = pad_w as usize;
    let ph = pad_h as usize;
    let sw = scaled_w as usize;
    let sh = scaled_h as usize;
    let op = outer_pad as usize;
    let hw = pw * ph;
    // Extra right/bottom 32-alignment margin stays 0.0 in normalized space (= ImageNet mean).
    let mut input = vec![0.0f32; 3 * hw];
    let raw = img.as_raw();
    let mean = det.config.mean;
    let inv_std = [
        1.0 / (255.0 * det.config.std[0]),
        1.0 / (255.0 * det.config.std[1]),
        1.0 / (255.0 * det.config.std[2]),
    ];
    let bias = [
        mean[0] / det.config.std[0],
        mean[1] / det.config.std[1],
        mean[2] / det.config.std[2],
    ];

    // PP-OCRv6 Det expects BGR channel order in NCHW layout.
    // Replicate edge pixels across the `op`-pixel outer border so edge-touching text
    // has natural background continuity instead of a sharp artificial frame step.
    let (ch0, rest) = input.split_at_mut(hw);
    let (ch1, ch2) = rest.split_at_mut(hw);
    let fill_h = (sh + 2 * op).min(ph);
    let fill_w = (sw + 2 * op).min(pw);
    for dy in 0..fill_h {
        let sy = dy.saturating_sub(op).min(sh - 1);
        let src_row_off = sy * sw * 3;
        let dst_row_off = dy * pw;
        for dx in 0..fill_w {
            let sx = dx.saturating_sub(op).min(sw - 1);
            let s = src_row_off + sx * 3;
            let idx = dst_row_off + dx;
            ch0[idx] = (raw[s + 2] as f32) * inv_std[0] - bias[0];
            ch1[idx] = (raw[s + 1] as f32) * inv_std[1] - bias[1];
            ch2[idx] = (raw[s] as f32) * inv_std[2] - bias[2];
        }
    }

    let tensor = Tensor::<f32>::from_array(([1usize, 3, ph, pw], input.into_boxed_slice()))
        .map_err(|e| format!("构造 Det 输入张量失败: {e}"))?;
    let outputs = det
        .session
        .run(ort::inputs!["x" => tensor])
        .map_err(|e| format!("Det 推理失败: {e}"))?;
    let (shape, prob_map) = outputs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("提取 Det 输出张量失败: {e}"))?;

    let (map_h, map_w) = if shape.len() == 4 {
        (shape[2].max(0) as usize, shape[3].max(0) as usize)
    } else if shape.len() == 3 {
        (shape[1].max(0) as usize, shape[2].max(0) as usize)
    } else {
        return Err(format!("未知的 Det 输出维度: {:?}", shape));
    };
    if map_h == 0 || map_w == 0 || prob_map.len() < map_h * map_w {
        return Ok(Vec::new());
    }

    let pad_off_x = (map_w as f32) * (outer_pad as f32 / pad_w as f32);
    let pad_off_y = (map_h as f32) * (outer_pad as f32 / pad_h as f32);
    let valid_map_w = (map_w as f32) * (scaled_w as f32 / pad_w as f32);
    let valid_map_h = (map_h as f32) * (scaled_h as f32 / pad_h as f32);

    Ok(extract_db_boxes_from_prob_map_padded(
        &prob_map[..map_h * map_w],
        map_w,
        map_h,
        pad_off_x,
        pad_off_y,
        valid_map_w,
        valid_map_h,
        ow,
        oh,
        &det.config,
    ))
}

#[cfg(test)]
pub(super) fn extract_db_boxes_from_prob_map(
    prob: &[f32],
    map_w: usize,
    map_h: usize,
    orig_w: u32,
    orig_h: u32,
    cfg: &DetConfig,
) -> Vec<DetBox> {
    extract_db_boxes_from_prob_map_padded(
        prob,
        map_w,
        map_h,
        0.0,
        0.0,
        map_w as f32,
        map_h as f32,
        orig_w,
        orig_h,
        cfg,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_db_boxes_from_prob_map_padded(
    prob: &[f32],
    map_w: usize,
    map_h: usize,
    pad_off_x: f32,
    pad_off_y: f32,
    valid_map_w: f32,
    valid_map_h: f32,
    orig_w: u32,
    orig_h: u32,
    cfg: &DetConfig,
) -> Vec<DetBox> {
    let total = map_w * map_h;
    if total == 0 || prob.len() < total {
        return Vec::new();
    }
    let mut visited = vec![0u8; total];
    let mut queue: Vec<usize> = Vec::with_capacity(256);
    let mut boxes: Vec<DetBox> = Vec::new();

    let off_x = pad_off_x.clamp(0.0, (map_w as f32 - 1.0).max(0.0));
    let off_y = pad_off_y.clamp(0.0, (map_h as f32 - 1.0).max(0.0));
    let eff_w = valid_map_w.clamp(1.0, (map_w as f32 - off_x).max(1.0));
    let eff_h = valid_map_h.clamp(1.0, (map_h as f32 - off_y).max(1.0));
    let scale_x = orig_w as f32 / eff_w;
    let scale_y = orig_h as f32 / eff_h;

    for start_y in 0..map_h {
        let row_off = start_y * map_w;
        for start_x in 0..map_w {
            let start_idx = row_off + start_x;
            if visited[start_idx] != 0 || prob[start_idx] <= cfg.thresh {
                continue;
            }
            visited[start_idx] = 1;
            queue.clear();
            queue.push(start_idx);

            let mut min_x = start_x;
            let mut max_x = start_x;
            let mut min_y = start_y;
            let mut max_y = start_y;
            let mut head = 0usize;

            while head < queue.len() {
                let cur = queue[head];
                head += 1;
                let cx = cur % map_w;
                let cy = cur / map_w;
                if cx < min_x {
                    min_x = cx;
                }
                if cx > max_x {
                    max_x = cx;
                }
                if cy < min_y {
                    min_y = cy;
                }
                if cy > max_y {
                    max_y = cy;
                }

                if cx > 0 {
                    let n = cur - 1;
                    if visited[n] == 0 && prob[n] > cfg.thresh {
                        visited[n] = 1;
                        queue.push(n);
                    }
                }
                if cx + 1 < map_w {
                    let n = cur + 1;
                    if visited[n] == 0 && prob[n] > cfg.thresh {
                        visited[n] = 1;
                        queue.push(n);
                    }
                }
                if cy > 0 {
                    let n = cur - map_w;
                    if visited[n] == 0 && prob[n] > cfg.thresh {
                        visited[n] = 1;
                        queue.push(n);
                    }
                }
                if cy + 1 < map_h {
                    let n = cur + map_w;
                    if visited[n] == 0 && prob[n] > cfg.thresh {
                        visited[n] = 1;
                        queue.push(n);
                    }
                }
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if bw < 3.0 || bh < 2.0 {
                continue;
            }
            // Ignore any stray response completely inside the padded outer borders.
            if ((max_x + 1) as f32) <= off_x
                || ((max_y + 1) as f32) <= off_y
                || (min_x as f32) >= off_x + eff_w
                || (min_y as f32) >= off_y + eff_h
            {
                continue;
            }

            // Compute DBNet fast box score (mean probability over bounding rectangle).
            let mut score_sum = 0.0f32;
            for y in min_y..=max_y {
                let r = y * map_w;
                for x in min_x..=max_x {
                    score_sum += prob[r + x];
                }
            }
            let mean_score = score_sum / (bw * bh);
            if mean_score < cfg.box_thresh {
                continue;
            }

            // Expand box using DBNet Vatti-equivalent rectangle unclip distance:
            // d = (area * unclip_ratio) / perimeter.
            let area = bw * bh;
            let perim = 2.0 * (bw + bh);
            let d = (area * cfg.unclip_ratio) / perim.max(1.0);
            let dx = d;
            let dy = d * 0.92;

            let ux0 = (((min_x as f32 - dx) - off_x).max(0.0) * scale_x).floor() as i32;
            let uy0 = (((min_y as f32 - dy) - off_y).max(0.0) * scale_y).floor() as i32;
            let ux1 = ((((max_x + 1) as f32 + dx) - off_x).clamp(0.0, eff_w) * scale_x).ceil() as i32;
            let uy1 = ((((max_y + 1) as f32 + dy) - off_y).clamp(0.0, eff_h) * scale_y).ceil() as i32;

            let x0 = ux0.clamp(0, orig_w as i32 - 1);
            let y0 = uy0.clamp(0, orig_h as i32 - 1);
            let x1 = ux1.clamp(x0 + 1, orig_w as i32);
            let y1 = uy1.clamp(y0 + 1, orig_h as i32);

            let cx0 = ((min_x as f32 - off_x).max(0.0) * scale_x).floor() as i32;
            let cy0 = ((min_y as f32 - off_y).max(0.0) * scale_y).floor() as i32;
            let cx1 = ((((max_x + 1) as f32) - off_x).clamp(0.0, eff_w) * scale_x).ceil() as i32;
            let cy1 = ((((max_y + 1) as f32) - off_y).clamp(0.0, eff_h) * scale_y).ceil() as i32;
            let core_x0 = cx0.clamp(0, orig_w as i32 - 1);
            let core_y0 = cy0.clamp(0, orig_h as i32 - 1);
            let core_x1 = cx1.clamp(core_x0 + 1, orig_w as i32);
            let core_y1 = cy1.clamp(core_y0 + 1, orig_h as i32);

            if x1 - x0 >= 4 && y1 - y0 >= 4 {
                boxes.push(DetBox {
                    x0,
                    y0,
                    x1,
                    y1,
                    core_x0,
                    core_y0,
                    core_x1,
                    core_y1,
                });
            }
        }
    }

    sort_boxes_reading_order(&mut boxes);
    boxes
}

pub(super) fn sort_boxes_reading_order(boxes: &mut [DetBox]) {
    if boxes.len() <= 1 {
        return;
    }
    // 1. Strict total-order sort by (y0, x0) — guaranteed transitive.
    boxes.sort_by_key(|b| (b.y0, b.x0));
    // 2. Group consecutive boxes on the same horizontal band and sort each band by (x0, y0).
    let mut start = 0usize;
    while start < boxes.len() {
        let band_y = boxes[start].y0;
        let band_tol = (boxes[start].height() / 2).max(6);
        let mut end = start + 1;
        while end < boxes.len() && (boxes[end].y0 - band_y).abs() <= band_tol {
            end += 1;
        }
        boxes[start..end].sort_by_key(|b| (b.x0, b.y0));
        start = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn det_pad_layout_preserves_aspect_ratio_and_aligns_to_32() {
        let (sw, sh, pw, ph, pad) = compute_det_pad_layout(1920, 1080, 1600);
        assert_eq!(pad, DET_OUTER_PAD);
        assert_eq!((sw, sh), (1600, 900));
        assert_eq!(pw % 32, 0);
        assert_eq!(ph % 32, 0);
        assert!(pw >= sw + 2 * pad && ph >= sh + 2 * pad);

        // Narrow 320x46 tooltip strip must NOT be squashed vertically to 32px
        let (sw2, sh2, pw2, ph2, pad2) = compute_det_pad_layout(320, 46, 1600);
        assert_eq!((sw2, sh2, pad2), (320, 46, 8));
        assert_eq!((pw2, ph2), (352, 64));

        let (sw3, sh3, pw3, ph3, pad3) = compute_det_pad_layout(100, 40, 640);
        assert_eq!((sw3, sh3, pad3), (100, 40, 8));
        assert_eq!((pw3, ph3), (128, 64));
    }

    #[test]
    fn extract_db_boxes_maps_padded_coords_and_ignores_padding_margin() {
        let map_w = 128;
        let map_h = 64;
        let mut prob = vec![0.0f32; map_w * map_h];
        // Real blob inside valid region [8..108, 8..48] (original [0..100, 0..40])
        for y in 18..28 {
            for x in 28..68 {
                prob[y * map_w + x] = 0.85;
            }
        }
        // Stray blob strictly inside padded bottom margin (y in 52..60 >= 8 + 40)
        for y in 52..60 {
            for x in 10..40 {
                prob[y * map_w + x] = 0.90;
            }
        }
        let cfg = DetConfig::default();
        let boxes = extract_db_boxes_from_prob_map_padded(
            &prob, map_w, map_h, 8.0, 8.0, 100.0, 40.0, 100, 40, &cfg,
        );
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        assert_eq!((b.core_x0, b.core_y0, b.core_x1, b.core_y1), (20, 10, 60, 20));
    }

    #[test]
    fn extract_db_boxes_finds_and_unclips_high_prob_blob() {
        let map_w = 64;
        let map_h = 32;
        let mut prob = vec![0.0f32; map_w * map_h];
        for y in 10..16 {
            for x in 12..36 {
                prob[y * map_w + x] = 0.85;
            }
        }
        let cfg = DetConfig::default();
        let boxes = extract_db_boxes_from_prob_map(&prob, map_w, map_h, 128, 64, &cfg);
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        // Scaled 2x from [12..36, 10..16] => core [24..72, 20..32], unclipped slightly outward
        assert_eq!((b.core_x0, b.core_y0, b.core_x1, b.core_y1), (24, 20, 72, 32));
        assert!(b.x0 < 24 && b.x1 > 72);
        assert!(b.y0 < 20 && b.y1 > 32);
    }

    #[test]
    fn reading_order_sort_handles_staggered_boxes_without_panic() {
        let mk = |x0, y0, x1, y1| DetBox {
            x0,
            y0,
            x1,
            y1,
            core_x0: x0,
            core_y0: y0,
            core_x1: x1,
            core_y1: y1,
        };
        // Staggered y-coordinates that violate transitivity in approximate comparators.
        let mut boxes: Vec<DetBox> = (0..32)
            .map(|i| mk(((31 - i) * 17) % 400, i * 4, ((31 - i) * 17) % 400 + 60, i * 4 + 20))
            .collect();
        sort_boxes_reading_order(&mut boxes);
        assert_eq!(boxes.len(), 32);

        // Two boxes on the same horizontal band sort left-to-right; lower band comes after.
        let mut simple = vec![
            mk(200, 10, 260, 30),
            mk(20, 13, 80, 33),
            mk(10, 60, 90, 80),
        ];
        sort_boxes_reading_order(&mut simple);
        assert_eq!(simple[0].x0, 20);
        assert_eq!(simple[1].x0, 200);
        assert_eq!(simple[2].y0, 60);
    }
}
