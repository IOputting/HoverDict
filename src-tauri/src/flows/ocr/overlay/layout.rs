//! Overlay block rectangle clamping, UI bullet cleanup, and per-block language resolution.

use crate::core::lang::{detect_language, resolve_target_language};

/// Strip WinRT/Tesseract radio-button & checkbox OCR artifacts (e.g. `C) Small`,
/// `O Standard`, `O Large`, `o Light`, `O Dark`) from short single-line UI labels so
/// translation engines don't translate `O` as "氧" or `o` as "哦".
pub(super) fn strip_ui_bullet_ocr_artifacts(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() > 48 || t.contains('\n') {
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
        let is_radio_glyph = matches!(
            first,
            "O" | "o" | "0" | "○" | "●" | "◎" | "◉" | "◯" | "☐" | "☑" | "□" | "■" | "©" | "®"
        );
        let second_is_cap_label = second
            .chars()
            .next()
            .map(|c| c.is_ascii_uppercase())
            .unwrap_or(false)
            && second.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2;
        if is_radio_glyph && second_is_cap_label && word_count <= 4 {
            if let Some(idx) = t.find(second) {
                return t[idx..].trim().to_string();
            }
        }
    }
    t.to_string()
}

/// Trim slight padding overlaps between adjacent overlay blocks without ever chopping
/// a tall paragraph vertically when a side-column caption or nested box sits beside it.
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
            if ox <= 0.001 || oy <= 0.001 {
                continue;
            }
            let min_w = aw.min(bw).max(1e-6);
            let min_h = ah.min(bh).max(1e-6);
            let rx_ov = ox / min_w;
            let ry_ov = oy / min_h;

            if ry_ov < 0.45 && rx_ov >= 0.45 {
                // Vertically adjacent blocks in the same column: split gently along their horizontal boundary
                // without shrinking either block past 85% of its original unpadded OCR height.
                let (_, oay, _, oah) = orig_rects[i];
                let (_, oby, _, obh) = orig_rects[j];
                if ay <= by {
                    let mid = (ay + ah + by) * 0.5;
                    raw_rects[i].3 = (mid - ay).max(oah * 0.85).max(0.012);
                    let max_new_by = oby + obh * 0.15;
                    let new_by = mid.max(by).min(max_new_by);
                    raw_rects[j].3 = ((by + bh) - new_by).max(obh * 0.85).max(0.012);
                    raw_rects[j].1 = new_by;
                } else {
                    let mid = (by + bh + ay) * 0.5;
                    raw_rects[j].3 = (mid - by).max(obh * 0.85).max(0.012);
                    let max_new_ay = oay + oah * 0.15;
                    let new_ay = mid.max(ay).min(max_new_ay);
                    raw_rects[i].3 = ((ay + ah) - new_ay).max(oah * 0.85).max(0.012);
                    raw_rects[i].1 = new_ay;
                }
            } else if rx_ov < 0.45 {
                // Side-by-side blocks (e.g. main article paragraph + right figure caption):
                // trim ONLY horizontally along the shared side edge so vertical bounds stay intact.
                let (oax, _, oaw, _) = orig_rects[i];
                let (obx, _, obw, _) = orig_rects[j];
                if ax <= bx {
                    let mid = (ax + aw + bx) * 0.5;
                    raw_rects[i].2 = (mid - ax).max(oaw * 0.85).max(0.015);
                    let max_new_bx = obx + obw * 0.15;
                    let new_bx = mid.max(bx).min(max_new_bx);
                    raw_rects[j].2 = ((bx + bw) - new_bx).max(obw * 0.85).max(0.015);
                    raw_rects[j].0 = new_bx;
                } else {
                    let mid = (bx + bw + ax) * 0.5;
                    raw_rects[j].2 = (mid - bx).max(obw * 0.85).max(0.015);
                    let max_new_ax = oax + oaw * 0.15;
                    let new_ax = mid.max(ax).min(max_new_ax);
                    raw_rects[i].2 = ((ax + aw) - new_ax).max(oaw * 0.85).max(0.015);
                    raw_rects[i].0 = new_ax;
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
        // Must never strip real English prose
        assert_eq!(strip_ui_bullet_ocr_artifacts("A wiki is a publication"), "A wiki is a publication");
        assert_eq!(strip_ui_bullet_ocr_artifacts("I am testing"), "I am testing");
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
}
