use image::{imageops, RgbImage};

use super::super::looks_garbled_latin;
use super::super::preprocess::{
    binarize_crop_adaptive, extract_color_contrast_crop, extract_white_text_mask,
    preprocess_crop_around,
};
use super::super::windows::{
    run_windows_ocr_boxes_gray, run_windows_ocr_boxes_rgb, run_windows_ocr_boxes_rgb_en,
    windows_has_english_engine,
};
use super::super::word_hit::{
    find_mixed_latin_reocr_rects, has_consensus_early_return, hit_test_below_icon,
    hit_test_candidate, is_strong_hit, select_best_candidate, HitCandidate, HitTier,
    HoverOcrHints, OcrBox,
};
use super::HoverOcrTuning;
fn collect_win_hits_and_boxes(
    sets: Vec<Vec<OcrBox>>,
    rx: i32,
    ry: i32,
    tol: i32,
    weight: i32,
    pass_id: u8,
) -> (Vec<HitCandidate>, Vec<Vec<OcrBox>>) {
    let mut hits = Vec::new();
    for b in &sets {
        if let Some(mut c) = hit_test_candidate(b, rx, ry, tol, weight) {
            c.pass_id = pass_id;
            hits.push(c);
        }
    }
    (hits, sets)
}

fn shift_box_sets_y(sets: Vec<Vec<OcrBox>>, dy: i32) -> Vec<Vec<OcrBox>> {
    sets.into_iter()
        .map(|mut boxes| {
            for b in &mut boxes {
                b.y += dy;
            }
            boxes
        })
        .collect()
}

fn collect_win_hits(
    sets: Vec<Vec<OcrBox>>,
    rx: i32,
    ry: i32,
    tol: i32,
    weight: i32,
    pass_id: u8,
) -> Vec<HitCandidate> {
    collect_win_hits_and_boxes(sets, rx, ry, tol, weight, pass_id).0
}

#[allow(clippy::too_many_arguments)]
fn run_windows_desktop_passes(
    crop: &RgbImage,
    strip_opt: Option<&(RgbImage, i32)>,
    rel_x: i32,
    rel_y: i32,
    tuning: &HoverOcrTuning,
    win_p1_scale: u32,
    win_p2_scale: u32,
    candidates: &mut Vec<HitCandidate>,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) {
    if is_cancelled() {
        return;
    }
    std::thread::scope(|s| {
        let h_full = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            collect_win_hits(
                run_windows_ocr_boxes_rgb(crop, win_p1_scale),
                rel_x,
                rel_y,
                tuning.full_hit_tol,
                10,
                1,
            )
        });
        let h_wm3 = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            match strip_opt {
                Some((strip, sry)) => {
                    let wm = extract_white_text_mask(strip, win_p2_scale);
                    if is_cancelled() {
                        return Vec::new();
                    }
                    collect_win_hits(
                        run_windows_ocr_boxes_gray(&wm, win_p2_scale as i32),
                        rel_x,
                        *sry,
                        tuning.strip_hit_tol,
                        28,
                        2,
                    )
                }
                None => Vec::new(),
            }
        });
        let h_wm2 = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            match strip_opt {
                Some((strip, sry)) => {
                    let wm = extract_white_text_mask(strip, win_p1_scale.max(1));
                    if is_cancelled() {
                        return Vec::new();
                    }
                    collect_win_hits(
                        run_windows_ocr_boxes_gray(&wm, win_p1_scale.max(1) as i32),
                        rel_x,
                        *sry,
                        tuning.strip_hit_tol,
                        24,
                        3,
                    )
                }
                None => Vec::new(),
            }
        });
        let h_bin = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            match strip_opt {
                Some((strip, sry)) => {
                    let bin = binarize_crop_adaptive(strip, win_p1_scale.max(1));
                    if is_cancelled() {
                        return Vec::new();
                    }
                    collect_win_hits(
                        run_windows_ocr_boxes_gray(&bin, win_p1_scale.max(1) as i32),
                        rel_x,
                        *sry,
                        tuning.strip_hit_tol,
                        14,
                        4,
                    )
                }
                None => Vec::new(),
            }
        });
        let h_strip_rgb = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            match strip_opt {
                Some((strip, sry)) => collect_win_hits(
                    run_windows_ocr_boxes_rgb(strip, win_p2_scale),
                    rel_x,
                    *sry,
                    tuning.strip_hit_tol,
                    26,
                    5,
                ),
                None => Vec::new(),
            }
        });
        let h_cc = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            match strip_opt {
                Some((strip, sry)) => {
                    let cc = extract_color_contrast_crop(strip, win_p2_scale, rel_x, *sry);
                    if is_cancelled() {
                        return Vec::new();
                    }
                    collect_win_hits(
                        run_windows_ocr_boxes_gray(&cc, win_p2_scale as i32),
                        rel_x,
                        *sry,
                        tuning.strip_hit_tol,
                        24,
                        6,
                    )
                }
                None => Vec::new(),
            }
        });

        for h in [h_wm3, h_wm2, h_strip_rgb, h_cc, h_bin, h_full] {
            if let Ok(mut list) = h.join() {
                candidates.append(&mut list);
            }
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReocrOutcome {
    TrustedFullWord,
    WeakOrEmpty,
}

#[derive(Default)]
struct ReocrState {
    succeeded: bool,
    tried: Vec<(i32, i32, u32)>,
}

impl ReocrState {
    fn can_try(&self, rect: (i32, i32, i32, i32), scale: u32) -> bool {
        if self.succeeded || self.tried.len() >= 2 {
            return false;
        }
        !self
            .tried
            .iter()
            .any(|&(tx0, tx1, ts)| ts == scale && (tx0 - rect.0).abs() <= 4 && (tx1 - rect.2).abs() <= 4)
    }

    fn record(&mut self, rect: (i32, i32, i32, i32), scale: u32, outcome: ReocrOutcome) {
        self.tried.push((rect.0, rect.2, scale));
        if outcome == ReocrOutcome::TrustedFullWord {
            self.succeeded = true;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_windows_normal_phase2(
    crop: &RgbImage,
    strip: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    sry: i32,
    tuning: &HoverOcrTuning,
    hints: &HoverOcrHints,
    win_p1_scale: u32,
    win_p2_scale: u32,
    candidates: &mut Vec<HitCandidate>,
    strip_box_sets: &mut Vec<Vec<OcrBox>>,
    reocr: &mut ReocrState,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    // Phase 2A (high-yield tier): local-polarity prep + color contrast + high-scale RGB
    std::thread::scope(|s| {
        let h_prep = s.spawn(|| {
            if is_cancelled() {
                return (Vec::new(), Vec::new());
            }
            let prep = preprocess_crop_around(strip, win_p2_scale, rel_x, sry);
            collect_win_hits_and_boxes(
                run_windows_ocr_boxes_gray(&prep, win_p2_scale as i32),
                rel_x,
                sry,
                tuning.strip_hit_tol,
                26,
                9,
            )
        });
        let h_cc = s.spawn(|| {
            if is_cancelled() {
                return (Vec::new(), Vec::new());
            }
            let cc = extract_color_contrast_crop(strip, win_p2_scale, rel_x, sry);
            collect_win_hits_and_boxes(
                run_windows_ocr_boxes_gray(&cc, win_p2_scale as i32),
                rel_x,
                sry,
                tuning.strip_hit_tol,
                24,
                3,
            )
        });
        let h_rgb3 = s.spawn(|| {
            if is_cancelled() {
                return (Vec::new(), Vec::new());
            }
            collect_win_hits_and_boxes(
                run_windows_ocr_boxes_rgb(strip, win_p2_scale),
                rel_x,
                sry,
                tuning.strip_hit_tol,
                22,
                4,
            )
        });

        for h in [h_prep, h_cc, h_rgb3] {
            if let Ok((mut list, mut bsets)) = h.join() {
                candidates.append(&mut list);
                strip_box_sets.append(&mut bsets);
            }
        }
    });

    if is_cancelled() {
        return None;
    }
    let rects = if windows_has_english_engine() {
        find_mixed_latin_reocr_rects(
            strip_box_sets,
            rel_x,
            sry,
            strip.width() as i32,
            strip.height() as i32,
        )
    } else {
        Vec::new()
    };
    if !reocr.succeeded {
        for rect in &rects {
            if is_cancelled() {
                return None;
            }
            if reocr.can_try(*rect, win_p2_scale) {
                let outcome = try_local_en_reocr_rect(
                    strip,
                    *rect,
                    rel_x,
                    sry,
                    tuning.strip_hit_tol,
                    win_p2_scale,
                    12,
                    candidates,
                );
                reocr.record(*rect, win_p2_scale, outcome);
                if reocr.succeeded {
                    break;
                }
            }
        }
    }
    if rects.is_empty() || reocr.succeeded {
        if let Some(early) = has_consensus_early_return(candidates) {
            return select_best_candidate(candidates, hints).or(Some(early));
        }
    }

    // Phase 2B (fallback tier): oversized headings, white-text masks & adaptive binarization
    if is_cancelled() {
        return None;
    }
    std::thread::scope(|s| {
        let h_full1 = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            let alt_scale = if win_p1_scale == 1 { 2 } else { 1 };
            collect_win_hits(
                run_windows_ocr_boxes_rgb(crop, alt_scale),
                rel_x,
                rel_y,
                tuning.wide_hit_tol,
                18,
                5,
            )
        });
        let h_full_cc = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            let cc = extract_color_contrast_crop(crop, win_p1_scale, rel_x, rel_y);
            collect_win_hits(
                run_windows_ocr_boxes_gray(&cc, win_p1_scale as i32),
                rel_x,
                rel_y,
                tuning.wide_hit_tol,
                20,
                10,
            )
        });
        let h_wm3 = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            let wm = extract_white_text_mask(strip, win_p2_scale);
            collect_win_hits(
                run_windows_ocr_boxes_gray(&wm, win_p2_scale as i32),
                rel_x,
                sry,
                tuning.strip_hit_tol,
                22,
                6,
            )
        });
        let h_wm2 = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            let wm = extract_white_text_mask(strip, win_p1_scale.max(1));
            collect_win_hits(
                run_windows_ocr_boxes_gray(&wm, win_p1_scale.max(1) as i32),
                rel_x,
                sry,
                tuning.strip_hit_tol,
                20,
                7,
            )
        });
        let h_bin = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            let bin = binarize_crop_adaptive(strip, win_p1_scale.max(1));
            collect_win_hits(
                run_windows_ocr_boxes_gray(&bin, win_p1_scale.max(1) as i32),
                rel_x,
                sry,
                tuning.strip_hit_tol,
                14,
                8,
            )
        });

        for h in [h_full1, h_full_cc, h_wm3, h_wm2, h_bin] {
            if let Ok(mut list) = h.join() {
                candidates.append(&mut list);
            }
        }
    });

    None
}

/// Targeted single-pass English re-OCR on the exact CJK-excluded bounding rectangle
/// `(x0, y0, x1, y1)` in `strip` coordinates (e.g. `45..126` for `读取Download文件`).
/// Returns `TrustedFullWord` only when it yields a clean pure-ASCII word (`>= 3` letters)
/// covering `rel_x` (strictly `Inside`, or `Near` vertically while horizontally inside the word).
#[allow(clippy::too_many_arguments)]
fn try_local_en_reocr_rect(
    strip: &RgbImage,
    rect: (i32, i32, i32, i32),
    rel_x: i32,
    sry: i32,
    tol: i32,
    scale: u32,
    pass_id: u8,
    candidates: &mut Vec<HitCandidate>,
) -> ReocrOutcome {
    let (sw, sh) = (strip.width() as i32, strip.height() as i32);
    let x0 = rect.0.clamp(0, sw);
    let y0 = rect.1.clamp(0, sh);
    let x1 = rect.2.clamp(0, sw);
    let y1 = rect.3.clamp(0, sh);
    if x1 - x0 < 12 || y1 - y0 < 8 {
        return ReocrOutcome::WeakOrEmpty;
    }

    let sub = imageops::crop_imm(strip, x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32)
        .to_image();
    let mut boxes = run_windows_ocr_boxes_rgb_en(&sub, scale);
    for b in &mut boxes {
        b.x += x0;
        b.y += y0;
    }
    if let Some(mut hit) = hit_test_candidate(&boxes, rel_x, sry, tol, 28) {
        let pure_ascii_alpha = hit.word.chars().all(|c| c.is_ascii_alphabetic());
        let ascii_letters = hit.word.len();
        let x_inside = hit
            .x_range
            .map(|(hx0, hx1)| rel_x >= hx0 && rel_x <= hx1)
            .unwrap_or(false);
        let tier_ok = hit.tier == HitTier::Inside || (hit.tier == HitTier::Near && x_inside);
        if tier_ok && ascii_letters >= 3 && !looks_garbled_latin(&hit.word) {
            hit.pass_id = pass_id;
            if hit.tier == HitTier::Near {
                hit.weight = 22;
            }
            candidates.push(hit);
            if pure_ascii_alpha {
                return ReocrOutcome::TrustedFullWord;
            }
        }
    }
    ReocrOutcome::WeakOrEmpty
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_windows_hover_passes(
    crop: &RgbImage,
    strip_opt: Option<&(RgbImage, i32)>,
    rel_x: i32,
    rel_y: i32,
    tuning: &HoverOcrTuning,
    hints: &HoverOcrHints,
    candidates: &mut Vec<HitCandidate>,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    let win_p1_scale: u32 = if tuning.dpi_scale >= 1.75 { 1 } else { 2 };
    let win_p2_scale: u32 = if tuning.dpi_scale >= 1.75 { 2 } else { 3 };

    if hints.is_desktop {
        run_windows_desktop_passes(
            crop,
            strip_opt,
            rel_x,
            rel_y,
            tuning,
            win_p1_scale,
            win_p2_scale,
            candidates,
            is_cancelled,
        );
    } else {
        // Phase 1: full RGB + strip RGB in parallel across installed languages, preserving
        // full box sets so mixed-script Latin fragmentation is detected BEFORE early return.
        let mut strip_box_sets: Vec<Vec<OcrBox>> = Vec::new();
        std::thread::scope(|s| {
            let h_full = s.spawn(|| {
                if is_cancelled() {
                    return (Vec::new(), Vec::new());
                }
                collect_win_hits_and_boxes(
                    run_windows_ocr_boxes_rgb(crop, win_p1_scale),
                    rel_x,
                    rel_y,
                    tuning.full_hit_tol,
                    18,
                    1,
                )
            });
            let h_strip = s.spawn(|| {
                if is_cancelled() {
                    return (Vec::new(), Vec::new());
                }
                match strip_opt {
                    Some((strip, sry)) => collect_win_hits_and_boxes(
                        run_windows_ocr_boxes_rgb(strip, win_p1_scale),
                        rel_x,
                        *sry,
                        tuning.strip_hit_tol,
                        18,
                        2,
                    ),
                    None => (Vec::new(), Vec::new()),
                }
            });
            if let Ok((mut list, bsets)) = h_full.join() {
                candidates.append(&mut list);
                if let Some((_, sry)) = strip_opt {
                    strip_box_sets.extend(shift_box_sets_y(bsets, *sry - rel_y));
                }
            }
            if let Ok((mut list, mut bsets)) = h_strip.join() {
                candidates.append(&mut list);
                strip_box_sets.append(&mut bsets);
            }
        });

        if is_cancelled() {
            return None;
        }

        let mut reocr = ReocrState::default();
        let mut p1_suspicious = false;
        if windows_has_english_engine() {
            if let Some((strip, sry)) = strip_opt {
                let rects = find_mixed_latin_reocr_rects(
                    &strip_box_sets,
                    rel_x,
                    *sry,
                    strip.width() as i32,
                    strip.height() as i32,
                );
                p1_suspicious = !rects.is_empty();
                // Method D first pass: try the continuous CJK boundary (B) at 2x scale.
                // If it returns WeakOrEmpty, leave the 2nd budget slot for Phase 2's 3x boundary (C).
                let p1_reocr_scale = win_p1_scale.max(2);
                if let Some(&first_rect) = rects.first() {
                    if reocr.can_try(first_rect, p1_reocr_scale) {
                        let outcome = try_local_en_reocr_rect(
                            strip,
                            first_rect,
                            rel_x,
                            *sry,
                            tuning.strip_hit_tol,
                            p1_reocr_scale,
                            11,
                            candidates,
                        );
                        reocr.record(first_rect, p1_reocr_scale, outcome);
                    }
                }
            }
        }

        // Allow Phase 1 early return when no suspicious mixed-script fragmentation was detected
        // or local EN re-OCR already resolved it cleanly.
        if !p1_suspicious || reocr.succeeded {
            if let Some(early) = has_consensus_early_return(candidates) {
                return select_best_candidate(candidates, hints).or(Some(early));
            }
        }

        if let Some((strip, sry)) = strip_opt {
            if let Some(early) = run_windows_normal_phase2(
                crop,
                strip,
                rel_x,
                rel_y,
                *sry,
                tuning,
                hints,
                win_p1_scale,
                win_p2_scale,
                candidates,
                &mut strip_box_sets,
                &mut reocr,
                is_cancelled,
            ) {
                return Some(early);
            }
        }
    }

    if is_cancelled() {
        return None;
    }

    // If cursor is resting on a desktop icon graphic (no direct hit yet), scan further below rel_y.
    // Strictly gated to desktop icons so normal body text / whitespace never jumps to another line.
    let has_direct_strong = candidates.iter().any(|c| c.direct && is_strong_hit(&c.word));
    if !has_direct_strong && hints.is_desktop {
        let by1 = ((rel_y + tuning.below_icon_y1_off).max(0) as u32).min(crop.height());
        let by2 = ((rel_y + tuning.below_icon_y2_off).max(0) as u32).min(crop.height());
        if by2 > by1 + 14 {
            let lower = imageops::crop_imm(crop, 0, by1, crop.width(), by2 - by1).to_image();
            std::thread::scope(|s| {
                let h_lwm = s.spawn(|| {
                    if is_cancelled() {
                        return Vec::new();
                    }
                    let wm = extract_white_text_mask(&lower, win_p1_scale.max(1));
                    if is_cancelled() {
                        return Vec::new();
                    }
                    run_windows_ocr_boxes_gray(&wm, win_p1_scale.max(1) as i32)
                        .into_iter()
                        .filter_map(|b| hit_test_below_icon(&b, rel_x, 16))
                        .collect::<Vec<_>>()
                });
                let h_lrgb = s.spawn(|| {
                    if is_cancelled() {
                        return Vec::new();
                    }
                    run_windows_ocr_boxes_rgb(&lower, win_p1_scale)
                        .into_iter()
                        .filter_map(|b| hit_test_below_icon(&b, rel_x, 12))
                        .collect::<Vec<_>>()
                });
                for h in [h_lwm, h_lrgb] {
                    if let Ok(mut list) = h.join() {
                        candidates.append(&mut list);
                    }
                }
            });
        }
    }

    None
}
