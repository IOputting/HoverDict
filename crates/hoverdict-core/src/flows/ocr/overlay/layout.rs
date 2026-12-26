//! Overlay block rectangle clamping, UI bullet cleanup, and per-block language resolution.

use crate::core::lang::{detect_language, resolve_target_language};

/// Strip WinRT/Tesseract radio-button & checkbox OCR artifacts (e.g. `C) Small`,
/// `O Standard`, `O Large`, `o Light`, `O Dark`) from short single-line UI labels so
/// translation engines don't translate `O` as "氧" or `o` as "哦".
pub(super) fn strip_ui_bullet_ocr_artifacts(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() > 96 || t.contains('\n') {
        return t.to_string();
    }
    for prefix in ["C) ", "c) ", "O) ", "o) ", "0) ", "() ", "[] ", "[ ] "] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let rest = rest.trim_start();
            if rest.chars().next().map(|c| c.is_alphabetic()).unwrap_or(false) {
                return rest.to_string();
            }
        }
    }
    let mut parts = t.split_whitespace();
    if let (Some(first), Some(second)) = (parts.next(), parts.next()) {
        let word_count = 2 + parts.count();
        let is_unambiguous_icon = matches!(
            first,
            "○" | "●"
                | "◎"
                | "◉"
                | "◯"
                | "☐"
                | "☑"
                | "□"
                | "■"
                | "©"
                | "®"
                | "@"
                | "✓"
                | "✔"
                | "✗"
                | "✘"
                | "•"
                | "·"
        );
        let is_ambiguous_radio = matches!(first, "O" | "o" | "0" | "×");
        let second_is_cap_label = second
            .chars()
            .next()
            .map(|c| c.is_ascii_uppercase())
            .unwrap_or(false)
            && second.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2;
        if second_is_cap_label && (is_unambiguous_icon || (is_ambiguous_radio && word_count <= 4)) {
            if let Some(idx) = t.find(second) {
                return t[idx..].trim().to_string();
            }
        }
    }
    t.to_string()
}

pub(super) type NormRect = (f64, f64, f64, f64);

/// Compute normalized `(orig_rect, padded_rect)` in pixel space first so:
/// 1. Narrow right/bottom-edge boxes never panic from invalid `clamp(min, max)` bounds.
/// 2. Padding scales with line height (`1..=3` px) instead of screenshot percentage,
///    preventing 4K full-screen captures from bloating small labels.
pub(super) fn compute_padded_block_rects(
    b_x: i32,
    b_y: i32,
    b_w: i32,
    b_h: i32,
    est_lines: usize,
    img_w: u32,
    img_h: u32,
) -> (NormRect, NormRect) {
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;
    let ox0 = (b_x as f64).clamp(0.0, (iw - 1.0).max(0.0));
    let oy0 = (b_y as f64).clamp(0.0, (ih - 1.0).max(0.0));
    let ox1 = ((b_x.saturating_add(b_w.max(1))) as f64).clamp(ox0 + 1.0, iw);
    let oy1 = ((b_y.saturating_add(b_h.max(1))) as f64).clamp(oy0 + 1.0, ih);

    let line_h = ((oy1 - oy0) / est_lines.max(1) as f64).max(1.0);
    let pad_x = (line_h * 0.10).round().clamp(1.0, 3.0);
    // For readable single-line labels/table cells (6..20px tall, including ink-refined
    // 10-12px UI labels whose glyph height is 7-9px), borrow up to 4px vertical padding to
    // reach ~20px height. `clamp_overlay_rects` trims any collision with neighboring lines.
    let pad_y = if est_lines <= 1 && (6.0..20.0).contains(&line_h) {
        ((20.0 - line_h) * 0.5).ceil().clamp(pad_x, 4.0)
    } else {
        pad_x
    };
    let px0 = (ox0 - pad_x).clamp(0.0, (iw - 1.0).max(0.0));
    let py0 = (oy0 - pad_y).clamp(0.0, (ih - 1.0).max(0.0));
    let px1 = (ox1 + pad_x).clamp(px0 + 1.0, iw);
    let py1 = (oy1 + pad_y).clamp(py0 + 1.0, ih);

    (
        (ox0 / iw, oy0 / ih, (ox1 - ox0) / iw, (oy1 - oy0) / ih),
        (px0 / iw, py0 / ih, (px1 - px0) / iw, (py1 - py0) / ih),
    )
}

/// Trim slight padding overlaps between adjacent overlay blocks without ever chopping
/// a tall paragraph vertically when a side-column caption or nested box sits beside it.
/// Shrinks only padding margins first before touching unpadded OCR text bounds.
pub(super) fn clamp_overlay_rects(
    raw_rects: &mut [(f64, f64, f64, f64)],
    orig_rects: &[(f64, f64, f64, f64)],
) {
    for i in 0..raw_rects.len() {
        for j in (i + 1)..raw_rects.len() {
            let (ax, ay, aw, ah) = raw_rects[i];
            let (bx, by, bw, bh) = raw_rects[j];
            let ox = (ax + aw).min(bx + bw) - ax.max(bx);
            let oy = (ay + ah).min(by + bh) - ay.max(by);
            if ox <= 1e-4 || oy <= 1e-4 {
                continue;
            }
            let min_w = aw.min(bw).max(1e-6);
            let min_h = ah.min(bh).max(1e-6);
            let rx_ov = ox / min_w;
            let ry_ov = oy / min_h;

            if ry_ov < 0.45 && rx_ov >= 0.45 {
                // Vertically adjacent blocks in the same column: prefer trimming only padding
                // before touching the unpadded OCR bounds.
                let (_, oay, _, oah) = orig_rects[i];
                let (_, oby, _, obh) = orig_rects[j];
                if ay <= by {
                    let mid = (ay + ah + by) * 0.5;
                    let orig_clear = (oay + oah) <= oby + 1e-6;
                    let floor_a = if orig_clear { oay + oah } else { ay + oah * 0.85 };
                    let cap_b = if orig_clear { oby } else { oby + obh * 0.15 };
                    let new_a_end = mid.max(floor_a).min(ay + ah);
                    raw_rects[i].3 = (new_a_end - ay).max(1e-4);
                    let new_by = mid.max(by).min(cap_b);
                    raw_rects[j].3 = ((by + bh) - new_by).max(obh * 0.85).max(1e-4);
                    raw_rects[j].1 = new_by;
                } else {
                    let mid = (by + bh + ay) * 0.5;
                    let orig_clear = (oby + obh) <= oay + 1e-6;
                    let floor_b = if orig_clear { oby + obh } else { by + obh * 0.85 };
                    let cap_a = if orig_clear { oay } else { oay + oah * 0.15 };
                    let new_b_end = mid.max(floor_b).min(by + bh);
                    raw_rects[j].3 = (new_b_end - by).max(1e-4);
                    let new_ay = mid.max(ay).min(cap_a);
                    raw_rects[i].3 = ((ay + ah) - new_ay).max(oah * 0.85).max(1e-4);
                    raw_rects[i].1 = new_ay;
                }
            } else if rx_ov < 0.45 {
                // Side-by-side blocks (e.g. main article paragraph + right figure caption):
                // trim ONLY horizontally along the shared side edge so vertical bounds stay intact.
                let (oax, _, oaw, _) = orig_rects[i];
                let (obx, _, obw, _) = orig_rects[j];
                if ax <= bx {
                    let mid = (ax + aw + bx) * 0.5;
                    let orig_clear = (oax + oaw) <= obx + 1e-6;
                    let floor_a = if orig_clear { oax + oaw } else { ax + oaw * 0.85 };
                    let cap_b = if orig_clear { obx } else { obx + obw * 0.15 };
                    let new_a_end = mid.max(floor_a).min(ax + aw);
                    raw_rects[i].2 = (new_a_end - ax).max(1e-4);
                    let new_bx = mid.max(bx).min(cap_b);
                    raw_rects[j].2 = ((bx + bw) - new_bx).max(obw * 0.85).max(1e-4);
                    raw_rects[j].0 = new_bx;
                } else {
                    let mid = (bx + bw + ax) * 0.5;
                    let orig_clear = (obx + obw) <= oax + 1e-6;
                    let floor_b = if orig_clear { obx + obw } else { bx + obw * 0.85 };
                    let cap_a = if orig_clear { oax } else { oax + oaw * 0.15 };
                    let new_b_end = mid.max(floor_b).min(bx + bw);
                    raw_rects[j].2 = (new_b_end - bx).max(1e-4);
                    let new_ax = mid.max(ax).min(cap_a);
                    raw_rects[i].2 = ((ax + aw) - new_ax).max(oaw * 0.85).max(1e-4);
                    raw_rects[i].0 = new_ax;
                }
            } else {
                // High overlap on BOTH axes (rx_ov >= 0.45 && ry_ov >= 0.45):
                // First revert both to their unpadded OCR bounds; if they still overlap
                // heavily (e.g. duplicate detection or heading/body collision), suppress the
                // smaller block so translated text never paints over another block.
                raw_rects[i] = orig_rects[i];
                raw_rects[j] = orig_rects[j];
                let (ax2, ay2, aw2, ah2) = raw_rects[i];
                let (bx2, by2, bw2, bh2) = raw_rects[j];
                let ox2 = (ax2 + aw2).min(bx2 + bw2) - ax2.max(bx2);
                let oy2 = (ay2 + ah2).min(by2 + bh2) - ay2.max(by2);
                if ox2 > 1e-4 && oy2 > 1e-4 {
                    let rx2 = ox2 / aw2.min(bw2).max(1e-6);
                    let ry2 = oy2 / ah2.min(bh2).max(1e-6);
                    if rx2 >= 0.45 && ry2 >= 0.45 {
                        if aw2 * ah2 >= bw2 * bh2 {
                            raw_rects[j].2 = 0.0;
                            raw_rects[j].3 = 0.0;
                        } else {
                            raw_rects[i].2 = 0.0;
                            raw_rects[i].3 = 0.0;
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn count_cjk_and_latin(s: &str) -> (usize, usize) {
    let mut cjk = 0usize;
    let mut latin = 0usize;
    for ch in s.chars() {
        let cp = ch as u32;
        if (0x4E00..=0x9FFF).contains(&cp) || (0x3400..=0x4DBF).contains(&cp) {
            cjk += 1;
        } else if ch.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    (cjk, latin)
}

pub(super) fn resolve_overlay_block_langs(
    block_text: &str,
    page_is_mostly_english: bool,
) -> Option<(&'static str, String)> {
    let (cjk, latin) = count_cjk_and_latin(block_text);
    if page_is_mostly_english {
        if cjk > 0 && latin < 3 {
            return None;
        }
        if latin >= 3 {
            return Some(("en", "zh-CN".into()));
        }
    }
    let detected = detect_language(block_text);
    let target = resolve_target_language(detected, "auto");
    Some((detected, target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_langs_handles_mixed_cjk_and_english_pages() {
        assert_eq!(resolve_overlay_block_langs("提示", true), None);
        assert_eq!(
            resolve_overlay_block_langs("步骤1: Click here to continue", true),
            Some(("en", "zh-CN".into()))
        );
        assert_eq!(
            resolve_overlay_block_langs("这是一段中文说明", false),
            Some(("zh-CN", "en".into()))
        );
    }

    #[test]
    fn strip_ui_bullet_ocr_artifacts_cleans_radio_labels_only() {
        assert_eq!(strip_ui_bullet_ocr_artifacts("C) Small"), "Small");
        assert_eq!(strip_ui_bullet_ocr_artifacts("O Standard"), "Standard");
        assert_eq!(strip_ui_bullet_ocr_artifacts("O Large"), "Large");
        assert_eq!(strip_ui_bullet_ocr_artifacts("o Light"), "Light");
        assert_eq!(strip_ui_bullet_ocr_artifacts("O Dark"), "Dark");
        assert_eq!(strip_ui_bullet_ocr_artifacts("0 Wide"), "Wide");
        assert_eq!(strip_ui_bullet_ocr_artifacts("C) Automatic"), "Automatic");
        assert_eq!(
            strip_ui_bullet_ocr_artifacts("@ Inspect PDF page dimensions and rotations"),
            "Inspect PDF page dimensions and rotations"
        );
        assert_eq!(
            strip_ui_bullet_ocr_artifacts("✓ Extract and straighten all original diagrams"),
            "Extract and straighten all original diagrams"
        );
        // Must never strip real English prose or long ambiguous "O ..." sentences
        assert_eq!(strip_ui_bullet_ocr_artifacts("A wiki is a publication"), "A wiki is a publication");
        assert_eq!(strip_ui_bullet_ocr_artifacts("I am testing"), "I am testing");
        assert_eq!(
            strip_ui_bullet_ocr_artifacts("O Captain my Captain our fearful trip is done"),
            "O Captain my Captain our fearful trip is done"
        );
    }

    #[test]
    fn clamp_overlay_rects_never_chops_tall_paragraph_beside_caption() {
        // Tall main article paragraph beside a right-column figure caption with slight horizontal overlap
        let orig = vec![
            (0.17, 0.45, 0.42, 0.35), // paragraph
            (0.57, 0.54, 0.25, 0.04), // right caption
        ];
        let mut raw = vec![
            (0.16, 0.44, 0.44, 0.37),
            (0.56, 0.53, 0.27, 0.06),
        ];
        clamp_overlay_rects(&mut raw, &orig);
        // Paragraph vertical height must stay completely untouched!
        assert!((raw[0].1 - 0.44).abs() < 1e-6);
        assert!((raw[0].3 - 0.37).abs() < 1e-6);
        // Caption must NOT be pushed vertically downward!
        assert!((raw[1].1 - 0.53).abs() < 1e-6);
        assert!((raw[1].3 - 0.06).abs() < 1e-6);
        // Horizontal boundary trimmed cleanly instead
        assert!(raw[0].0 + raw[0].2 <= raw[1].0 + 1e-6);
    }

    #[test]
    fn compute_padded_block_rects_never_panics_on_right_bottom_edge() {
        for (bx, by, bw, bh) in [
            (995, 500, 5, 16),
            (500, 998, 20, 2),
            (999, 999, 1, 1),
            (1050, 1050, 10, 10),
            (-10, -5, 12, 12),
        ] {
            let (orig, padded) = compute_padded_block_rects(bx, by, bw, bh, 1, 1000, 1000);
            for r in [orig, padded] {
                assert!(r.0 >= 0.0 && r.0 <= 1.0);
                assert!(r.1 >= 0.0 && r.1 <= 1.0);
                assert!(r.2 > 0.0 && r.0 + r.2 <= 1.0 + 1e-9);
                assert!(r.3 > 0.0 && r.1 + r.3 <= 1.0 + 1e-9);
            }
        }
    }

    #[test]
    fn compute_padded_block_rects_no_4k_percentage_bloat() {
        // 60x18 label on a 3840x2160 4K screenshot: padding should be 2px (10% of 18px),
        // NOT bloated to 1.5%-2% of 3840px (~77px).
        let (orig, padded) = compute_padded_block_rects(400, 300, 60, 18, 1, 3840, 2160);
        let orig_w_px = orig.2 * 3840.0;
        let pad_w_px = padded.2 * 3840.0;
        assert!((orig_w_px - 60.0).abs() < 1e-6);
        assert!((pad_w_px - 64.0).abs() < 1e-6);
    }

    #[test]
    fn compute_padded_block_rects_borrows_safe_vertical_space_for_small_labels() {
        // 12px tall Evaluation Board rows at 22px pitch: should borrow to 20px tall
        // (13.33 logical px at 150% DPI) while staying strictly non-overlapping.
        let (orig1, pad1) = compute_padded_block_rects(572, 1029, 88, 12, 1, 1081, 1348);
        let (orig2, pad2) = compute_padded_block_rects(572, 1051, 88, 12, 1, 1081, 1348);
        let h1_px = pad1.3 * 1348.0;
        assert!((h1_px - 20.0).abs() < 1e-6);
        let mut raw = vec![pad1, pad2];
        clamp_overlay_rects(&mut raw, &[orig1, orig2]);
        assert!(raw[0].1 + raw[0].3 < raw[1].1);
    }

    #[test]
    fn clamp_overlay_rects_resolves_high_overlap_collision() {
        let orig = vec![(0.1, 0.1, 0.5, 0.3), (0.2, 0.2, 0.4, 0.25)];
        let mut raw = orig.clone();
        clamp_overlay_rects(&mut raw, &orig);
        // Larger block preserved, colliding smaller block suppressed (zero size)
        assert!((raw[0].2 - 0.5).abs() < 1e-6 && (raw[0].3 - 0.3).abs() < 1e-6);
        assert_eq!(raw[1].2, 0.0);
        assert_eq!(raw[1].3, 0.0);
    }
}
