//! Overlay block rectangle clamping, UI bullet cleanup, and per-block language resolution.

use crate::core::lang::{detect_language, resolve_target_language};

fn is_unit_after_zero(token: &str) -> bool {
    let clean = token.trim_end_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | ')' | ']'));
    if matches!(
        clean,
        "Hz" | "KHz"
            | "MHz"
            | "GHz"
            | "THz"
            | "Vpp"
            | "Vrms"
            | "Vac"
            | "Vdc"
            | "MV"
            | "MW"
            | "MA"
            | "MF"
            | "KB"
            | "MB"
            | "GB"
            | "TB"
            | "PB"
            | "KiB"
            | "MiB"
            | "GiB"
            | "TiB"
            | "FPS"
            | "RPM"
            | "PPM"
            | "PPB"
            | "Ms"
            | "Us"
            | "Ns"
            | "Ps"
            | "Px"
            | "Pt"
            | "Pa"
            | "Deg"
            | "Rad"
            | "Volts"
            | "Watts"
            | "Amps"
            | "Ohms"
            | "Bytes"
            | "Bits"
            | "Seconds"
            | "Minutes"
            | "Hours"
            | "Percent"
    ) {
        return true;
    }
    // Mixed-case or all-uppercase short unit/acronym (e.g. `MHz`, `KHz`, `Vpp`, `dBm`)
    clean.len() <= 5 && clean.chars().skip(1).any(|c| c.is_ascii_uppercase())
}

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
        if first == "0" && (super::context::starts_with_term(t) || is_unit_after_zero(second)) {
            return t.to_string();
        }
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
            if let Some(rest) = t.strip_prefix(first).map(str::trim_start).filter(|r| !r.is_empty()) {
                return rest.to_string();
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
/// 3. Each direction's initial padding is bounded by `clear_px` (`[left, top, right, bottom]`)
///    from background obstacle scanning so a 1px table rule, underline, or icon next to the
///    ink box is never covered by initial padding.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_padded_block_rects(
    b_x: i32,
    b_y: i32,
    b_w: i32,
    b_h: i32,
    est_lines: usize,
    img_w: u32,
    img_h: u32,
    clear_px: [i32; 4],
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
    // reach ~20px height. Bounded by `clear_px` so detected lines/icons stay untouched.
    let pad_y = if est_lines <= 1 && (6.0..20.0).contains(&line_h) {
        ((20.0 - line_h) * 0.5).ceil().clamp(pad_x, 4.0)
    } else {
        pad_x
    };
    let pad_l = pad_x.min(clear_px[0].max(0) as f64);
    let pad_t = pad_y.min(clear_px[1].max(0) as f64);
    let pad_r = pad_x.min(clear_px[2].max(0) as f64);
    let pad_b = pad_y.min(clear_px[3].max(0) as f64);

    let px0 = (ox0 - pad_l).clamp(0.0, (iw - 1.0).max(0.0));
    let py0 = (oy0 - pad_t).clamp(0.0, (ih - 1.0).max(0.0));
    let px1 = (ox1 + pad_r).clamp(px0 + 1.0, iw);
    let py1 = (oy1 + pad_b).clamp(py0 + 1.0, ih);

    (
        (ox0 / iw, oy0 / ih, (ox1 - ox0) / iw, (oy1 - oy0) / ih),
        (px0 / iw, py0 / ih, (px1 - px0) / iw, (py1 - py0) / ih),
    )
}

/// Clamp normalized candidate expansion bounds `[min_x, min_y, max_x, max_y]` against
/// protected formula regions using true 2D intersection checks:
/// - Distant formulas that do not intersect the candidate expansion box are ignored.
/// - Formulas intersecting the block's own rect disable expansion completely (`[0.0; 4]`).
/// - Same-row / same-column / diagonal corner formulas clamp only the conflicting axis.
#[allow(clippy::too_many_arguments)]
pub(super) fn clamp_expand_bounds_for_regions(
    block: NormRect,
    mut min_x: f64,
    mut min_y: f64,
    mut max_x: f64,
    mut max_y: f64,
    regions: &[crate::platform::ocr::ppocr::formula::Region],
    iw: f64,
    ih: f64,
) -> Option<(f64, f64, f64, f64)> {
    let (rx_n, ry_n, rw_n, rh_n) = block;
    let rx_end = rx_n + rw_n;
    let ry_end = ry_n + rh_n;
    for r in regions {
        let left = (r.left as f64 / iw).clamp(0.0, 1.0);
        let right = (r.right as f64 / iw).clamp(0.0, 1.0);
        let top = (r.top as f64 / ih).clamp(0.0, 1.0);
        let bottom = (r.bottom as f64 / ih).clamp(0.0, 1.0);
        if right <= left || bottom <= top {
            continue;
        }
        // 2D intersection test against the full candidate expansion rectangle:
        // if completely disjoint, this formula cannot affect this block.
        if right <= min_x || left >= max_x || bottom <= min_y || top >= max_y {
            continue;
        }
        let own_x_ov = left < rx_end && right > rx_n;
        let own_y_ov = top < ry_end && bottom > ry_n;
        if own_x_ov && own_y_ov {
            // Block itself intersects a protected formula region: disallow expansion.
            return None;
        }
        if own_y_ov {
            // Same horizontal band: clamp left/right only.
            if right <= rx_n {
                min_x = min_x.max(right);
            } else if left >= rx_end {
                max_x = max_x.min(left);
            }
        } else if own_x_ov {
            // Same vertical column: clamp top/bottom only.
            if bottom <= ry_n {
                min_y = min_y.max(bottom);
            } else if top >= ry_end {
                max_y = max_y.min(top);
            }
        } else {
            // Diagonal corner obstacle: clamping either horizontal or vertical resolves
            // the corner overlap. Pick the axis that preserves more expansion area.
            let cand_min_x = if right <= rx_n { min_x.max(right) } else { min_x };
            let cand_max_x = if left >= rx_end { max_x.min(left) } else { max_x };
            let area_h = (cand_max_x - cand_min_x).max(0.0) * (max_y - min_y).max(0.0);

            let cand_min_y = if bottom <= ry_n { min_y.max(bottom) } else { min_y };
            let cand_max_y = if top >= ry_end { max_y.min(top) } else { max_y };
            let area_v = (max_x - min_x).max(0.0) * (cand_max_y - cand_min_y).max(0.0);

            if area_h >= area_v {
                min_x = cand_min_x;
                max_x = cand_max_x;
            } else {
                min_y = cand_min_y;
                max_y = cand_max_y;
            }
        }
    }
    Some((min_x, min_y, max_x, max_y))
}

fn intersect_rect(a: NormRect, b: NormRect) -> NormRect {
    let x0 = a.0.max(b.0);
    let y0 = a.1.max(b.1);
    let x1 = (a.0 + a.2).min(b.0 + b.2);
    let y1 = (a.1 + a.3).min(b.1 + b.3);
    if x1 <= x0 + 1e-4 || y1 <= y0 + 1e-4 {
        (x0, y0, 0.0, 0.0)
    } else {
        (x0, y0, x1 - x0, y1 - y0)
    }
}

fn split_vertical(
    top_r: &mut NormRect,
    bot_r: &mut NormRect,
    top_orig: NormRect,
    bot_orig: NormRect,
) {
    let (ay, ah) = (top_r.1, top_r.3);
    let (by, bh) = (bot_r.1, bot_r.3);
    let (_, oay, _, oah) = top_orig;
    let (_, oby, _, _) = bot_orig;
    let raw_mid = (ay + ah + by) * 0.5;
    let split = if (oay + oah) <= oby + 1e-6 {
        // Only padding overlapped: keep split inside the clear gap between original boxes.
        raw_mid.clamp(oay + oah, oby)
    } else {
        raw_mid
    }
    .clamp(ay + 1e-4, (by + bh - 1e-4).max(ay + 1e-4));
    let new_top_h = (split - ay).max(0.0);
    let new_bot_h = ((by + bh) - split).max(0.0);
    top_r.3 = if new_top_h > 1e-4 { new_top_h } else { 0.0 };
    bot_r.1 = split;
    bot_r.3 = if new_bot_h > 1e-4 { new_bot_h } else { 0.0 };
}

fn split_horizontal(
    left_r: &mut NormRect,
    right_r: &mut NormRect,
    left_orig: NormRect,
    right_orig: NormRect,
) {
    let (ax, aw) = (left_r.0, left_r.2);
    let (bx, bw) = (right_r.0, right_r.2);
    let (oax, _, oaw, _) = left_orig;
    let (obx, _, _, _) = right_orig;
    let raw_mid = (ax + aw + bx) * 0.5;
    let split = if (oax + oaw) <= obx + 1e-6 {
        raw_mid.clamp(oax + oaw, obx)
    } else {
        raw_mid
    }
    .clamp(ax + 1e-4, (bx + bw - 1e-4).max(ax + 1e-4));
    let new_left_w = (split - ax).max(0.0);
    let new_right_w = ((bx + bw) - split).max(0.0);
    left_r.2 = if new_left_w > 1e-4 { new_left_w } else { 0.0 };
    right_r.0 = split;
    right_r.2 = if new_right_w > 1e-4 { new_right_w } else { 0.0 };
}

/// Trim overlaps between adjacent overlay blocks without chopping a tall paragraph
/// vertically when a side-column caption sits beside it. Converges across passes so
/// surviving blocks are guaranteed non-overlapping, and never undoes earlier trims.
pub(super) fn clamp_overlay_rects(
    raw_rects: &mut [(f64, f64, f64, f64)],
    orig_rects: &[(f64, f64, f64, f64)],
) {
    for _pass in 0..3 {
        let mut changed = false;
        for i in 0..raw_rects.len() {
            if raw_rects[i].2 <= 1e-4 || raw_rects[i].3 <= 1e-4 {
                continue;
            }
            for j in (i + 1)..raw_rects.len() {
                let (ax, ay, aw, ah) = raw_rects[i];
                if aw <= 1e-4 || ah <= 1e-4 {
                    break;
                }
                let (bx, by, bw, bh) = raw_rects[j];
                if bw <= 1e-4 || bh <= 1e-4 {
                    continue;
                }
                let ox = (ax + aw).min(bx + bw) - ax.max(bx);
                let oy = (ay + ah).min(by + bh) - ay.max(by);
                if ox <= 1e-4 || oy <= 1e-4 {
                    continue;
                }
                changed = true;
                let min_w = aw.min(bw).max(1e-6);
                let min_h = ah.min(bh).max(1e-6);
                let rx_ov = ox / min_w;
                let ry_ov = oy / min_h;

                if ry_ov < 0.45 && rx_ov >= 0.45 {
                    let mut ri = raw_rects[i];
                    let mut rj = raw_rects[j];
                    if ay <= by {
                        split_vertical(&mut ri, &mut rj, orig_rects[i], orig_rects[j]);
                    } else {
                        split_vertical(&mut rj, &mut ri, orig_rects[j], orig_rects[i]);
                    }
                    raw_rects[i] = ri;
                    raw_rects[j] = rj;
                } else if rx_ov < 0.45 {
                    let mut ri = raw_rects[i];
                    let mut rj = raw_rects[j];
                    if ax <= bx {
                        split_horizontal(&mut ri, &mut rj, orig_rects[i], orig_rects[j]);
                    } else {
                        split_horizontal(&mut rj, &mut ri, orig_rects[j], orig_rects[i]);
                    }
                    raw_rects[i] = ri;
                    raw_rects[j] = rj;
                } else {
                    // High overlap on BOTH axes (rx_ov >= 0.45 && ry_ov >= 0.45):
                    // Strip padding by intersecting with orig_rects (preserving prior trims),
                    // then either split along a newly clean axis or suppress the smaller block.
                    raw_rects[i] = intersect_rect(raw_rects[i], orig_rects[i]);
                    raw_rects[j] = intersect_rect(raw_rects[j], orig_rects[j]);
                    let (ax2, ay2, aw2, ah2) = raw_rects[i];
                    let (bx2, by2, bw2, bh2) = raw_rects[j];
                    if aw2 <= 1e-4 || ah2 <= 1e-4 || bw2 <= 1e-4 || bh2 <= 1e-4 {
                        continue;
                    }
                    let ox2 = (ax2 + aw2).min(bx2 + bw2) - ax2.max(bx2);
                    let oy2 = (ay2 + ah2).min(by2 + bh2) - ay2.max(by2);
                    if ox2 > 1e-4 && oy2 > 1e-4 {
                        let rx2 = ox2 / aw2.min(bw2).max(1e-6);
                        let ry2 = oy2 / ah2.min(bh2).max(1e-6);
                        if ry2 < 0.45 && rx2 >= 0.45 {
                            let mut ri = raw_rects[i];
                            let mut rj = raw_rects[j];
                            if ay2 <= by2 {
                                split_vertical(&mut ri, &mut rj, orig_rects[i], orig_rects[j]);
                            } else {
                                split_vertical(&mut rj, &mut ri, orig_rects[j], orig_rects[i]);
                            }
                            raw_rects[i] = ri;
                            raw_rects[j] = rj;
                        } else if rx2 < 0.45 {
                            let mut ri = raw_rects[i];
                            let mut rj = raw_rects[j];
                            if ax2 <= bx2 {
                                split_horizontal(&mut ri, &mut rj, orig_rects[i], orig_rects[j]);
                            } else {
                                split_horizontal(&mut rj, &mut ri, orig_rects[j], orig_rects[i]);
                            }
                            raw_rects[i] = ri;
                            raw_rects[j] = rj;
                        } else if aw2 * ah2 >= bw2 * bh2 {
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
        if !changed {
            break;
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
        // Must never strip zero values in numeric parameters (O02)
        assert_eq!(strip_ui_bullet_ocr_artifacts("0 MHz"), "0 MHz");
        assert_eq!(strip_ui_bullet_ocr_artifacts("0 Hz"), "0 Hz");
        assert_eq!(strip_ui_bullet_ocr_artifacts("0 mV"), "0 mV");
        assert_eq!(strip_ui_bullet_ocr_artifacts("0 MHz offset"), "0 MHz offset");
        assert_eq!(strip_ui_bullet_ocr_artifacts("0 MB"), "0 MB");
        assert_eq!(strip_ui_bullet_ocr_artifacts("0 Vpp"), "0 Vpp");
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
    fn padded_block_rects_respects_zero_clearance_table_line() {
        // Single-line 12px tall block at y=[20, 32) with a table line right below (clear_b = 0).
        let (orig, pad) = compute_padded_block_rects(40, 20, 100, 12, 1, 400, 200, [10, 10, 10, 0]);
        // Bottom edge must NOT expand past y=32 (32/200 = 0.16).
        assert!(((pad.1 + pad.3) - (orig.1 + orig.3)).abs() < 1e-6);
        // Top edge is unobstructed (clear_t = 10), so it still borrows 4px upward (16/200 = 0.08).
        assert!((pad.1 - 16.0 / 200.0).abs() < 1e-6);
    }

    #[test]
    fn formula_avoidance_handles_distant_same_row_diagonal_and_overlapping_regions() {
        use crate::platform::ocr::ppocr::formula::Region;
        let iw = 1000.0;
        let ih = 1000.0;
        // Block at x=[100, 200), y=[400, 420), candidate expand x=[100, 280), y=[400, 460)
        let block = (0.10, 0.40, 0.10, 0.02);

        // 1. Distant formula at x=[210, 250), y=[20, 40): must NOT clamp right expansion!
        let distant = [Region {
            inline: false,
            left: 210,
            top: 20,
            right: 250,
            bottom: 40,
        }];
        let (min_x, min_y, max_x, max_y) =
            clamp_expand_bounds_for_regions(block, 0.10, 0.40, 0.28, 0.46, &distant, iw, ih)
                .unwrap();
        assert!((max_x - 0.28).abs() < 1e-6);
        assert!((max_y - 0.46).abs() < 1e-6);
        assert!((min_x - 0.10).abs() < 1e-6);
        assert!((min_y - 0.40).abs() < 1e-6);

        // 2. Same-row formula at x=[210, 250), y=[400, 420): clamps max_x to 0.21.
        let same_row = [Region {
            inline: true,
            left: 210,
            top: 400,
            right: 250,
            bottom: 420,
        }];
        let (_, _, max_x2, max_y2) =
            clamp_expand_bounds_for_regions(block, 0.10, 0.40, 0.28, 0.46, &same_row, iw, ih)
                .unwrap();
        assert!((max_x2 - 0.21).abs() < 1e-6);
        assert!((max_y2 - 0.46).abs() < 1e-6);

        // 3. Diagonal corner formula at x=[230, 270), y=[435, 455): expanded rect stays strictly disjoint.
        let diag = [Region {
            inline: false,
            left: 230,
            top: 435,
            right: 270,
            bottom: 455,
        }];
        let (dx0, dy0, dx1, dy1) =
            clamp_expand_bounds_for_regions(block, 0.10, 0.40, 0.28, 0.46, &diag, iw, ih).unwrap();
        let disjoint = dx1 <= 0.23 + 1e-6 || dx0 >= 0.27 - 1e-6 || dy1 <= 0.435 + 1e-6 || dy0 >= 0.455 - 1e-6;
        assert!(disjoint, "expanded rect ({dx0},{dy0},{dx1},{dy1}) overlapped diagonal formula");

        // 4. Overlapping formula: returns None (expansion disabled).
        let overlap = [Region {
            inline: true,
            left: 150,
            top: 405,
            right: 210,
            bottom: 415,
        }];
        assert!(
            clamp_expand_bounds_for_regions(block, 0.10, 0.40, 0.28, 0.46, &overlap, iw, ih)
                .is_none()
        );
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
            let (orig, padded) =
                compute_padded_block_rects(bx, by, bw, bh, 1, 1000, 1000, [16, 16, 16, 16]);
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
        let (orig, padded) =
            compute_padded_block_rects(400, 300, 60, 18, 1, 3840, 2160, [16, 16, 16, 16]);
        let orig_w_px = orig.2 * 3840.0;
        let pad_w_px = padded.2 * 3840.0;
        assert!((orig_w_px - 60.0).abs() < 1e-6);
        assert!((pad_w_px - 64.0).abs() < 1e-6);
    }

    #[test]
    fn compute_padded_block_rects_borrows_safe_vertical_space_for_small_labels() {
        // 12px tall Evaluation Board rows at 22px pitch: should borrow to 20px tall
        // (13.33 logical px at 150% DPI) while staying strictly non-overlapping.
        let (orig1, pad1) =
            compute_padded_block_rects(572, 1029, 88, 12, 1, 1081, 1348, [16, 16, 16, 16]);
        let (orig2, pad2) =
            compute_padded_block_rects(572, 1051, 88, 12, 1, 1081, 1348, [16, 16, 16, 16]);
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

    #[test]
    fn clamp_overlay_rects_guarantees_disjoint_for_29_30_40_45_percent_overlaps() {
        for pct in [0.29f64, 0.30, 0.40, 0.45] {
            let x2 = 0.10 * (1.0 - pct);
            for reversed in [false, true] {
                let mut orig = vec![(0.0, 0.1, 0.10, 0.05), (x2, 0.1, 0.10, 0.05)];
                if reversed {
                    orig.reverse();
                }
                let mut raw = orig.clone();
                clamp_overlay_rects(&mut raw, &orig);
                let live: Vec<_> = raw.iter().copied().filter(|r| r.2 > 1e-4 && r.3 > 1e-4).collect();
                assert!(!live.is_empty());
                for i in 0..live.len() {
                    for j in (i + 1)..live.len() {
                        let ox = (live[i].0 + live[i].2).min(live[j].0 + live[j].2)
                            - live[i].0.max(live[j].0);
                        let oy = (live[i].1 + live[i].3).min(live[j].1 + live[j].3)
                            - live[i].1.max(live[j].1);
                        assert!(
                            ox <= 1e-4 || oy <= 1e-4,
                            "pct={pct} reversed={reversed} still overlapped: {:?} vs {:?}",
                            live[i],
                            live[j]
                        );
                    }
                }
            }
        }
    }
}
