use image::{imageops, RgbImage};

use super::super::preprocess::{
    binarize_crop_adaptive, extract_color_contrast_crop, extract_white_text_mask,
    preprocess_crop_around,
};
use super::super::windows::{run_windows_ocr_boxes_gray, run_windows_ocr_boxes_rgb};
use super::super::word_hit::{
    has_consensus_early_return, hit_test_below_icon, hit_test_candidate, is_strong_hit,
    select_best_candidate, HitCandidate, HoverOcrHints, OcrBox,
};
use super::HoverOcrTuning;
fn collect_win_hits(
    sets: Vec<Vec<OcrBox>>,
    rx: i32,
    ry: i32,
    tol: i32,
    weight: i32,
    pass_id: u8,
) -> Vec<HitCandidate> {
    sets.into_iter()
        .filter_map(|b| {
            hit_test_candidate(&b, rx, ry, tol, weight).map(|mut c| {
                c.pass_id = pass_id;
                c
            })
        })
        .collect()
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
) {
    std::thread::scope(|s| {
        let h_full = s.spawn(|| {
            collect_win_hits(
                run_windows_ocr_boxes_rgb(crop, win_p1_scale),
                rel_x,
                rel_y,
                tuning.full_hit_tol,
                10,
                1,
            )
        });
        let h_wm3 = s.spawn(|| match strip_opt {
            Some((strip, sry)) => {
                let wm = extract_white_text_mask(strip, win_p2_scale);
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
        });
        let h_wm2 = s.spawn(|| match strip_opt {
            Some((strip, sry)) => {
                let wm = extract_white_text_mask(strip, win_p1_scale.max(1));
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
        });
        let h_bin = s.spawn(|| match strip_opt {
            Some((strip, sry)) => {
                let bin = binarize_crop_adaptive(strip, win_p1_scale.max(1));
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
        });
        let h_strip_rgb = s.spawn(|| match strip_opt {
            Some((strip, sry)) => collect_win_hits(
                run_windows_ocr_boxes_rgb(strip, win_p2_scale),
                rel_x,
                *sry,
                tuning.strip_hit_tol,
                26,
                5,
            ),
            None => Vec::new(),
        });
        let h_cc = s.spawn(|| match strip_opt {
            Some((strip, sry)) => {
                let cc = extract_color_contrast_crop(strip, win_p2_scale, rel_x, *sry);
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
        });

        for h in [h_wm3, h_wm2, h_strip_rgb, h_cc, h_bin, h_full] {
            if let Ok(mut list) = h.join() {
                candidates.append(&mut list);
            }
        }
    });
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
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    // Phase 2A (high-yield tier): local-polarity prep + color contrast + high-scale RGB
    std::thread::scope(|s| {
        let h_prep = s.spawn(|| {
            if is_cancelled() {
                return Vec::new();
            }
            let prep = preprocess_crop_around(strip, win_p2_scale, rel_x, sry);
            collect_win_hits(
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
                return Vec::new();
            }
            let cc = extract_color_contrast_crop(strip, win_p2_scale, rel_x, sry);
            collect_win_hits(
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
                return Vec::new();
            }
            collect_win_hits(
                run_windows_ocr_boxes_rgb(strip, win_p2_scale),
                rel_x,
                sry,
                tuning.strip_hit_tol,
                22,
                4,
            )
        });

        for h in [h_prep, h_cc, h_rgb3] {
            if let Ok(mut list) = h.join() {
                candidates.append(&mut list);
            }
        }
    });

    if is_cancelled() {
        return None;
    }
    if let Some(early) = has_consensus_early_return(candidates) {
        return select_best_candidate(candidates, hints).or(Some(early));
    }

    // Phase 2B (fallback tier): oversized headings, white-text masks & adaptive binarization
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
        );
    } else {
        // Phase 1: full RGB + strip RGB in parallel across installed languages.
        std::thread::scope(|s| {
            let h_full = s.spawn(|| {
                collect_win_hits(
                    run_windows_ocr_boxes_rgb(crop, win_p1_scale),
                    rel_x,
                    rel_y,
                    tuning.full_hit_tol,
                    18,
                    1,
                )
            });
            let h_strip = s.spawn(|| match strip_opt {
                Some((strip, sry)) => collect_win_hits(
                    run_windows_ocr_boxes_rgb(strip, win_p1_scale),
                    rel_x,
                    *sry,
                    tuning.strip_hit_tol,
                    18,
                    2,
                ),
                None => Vec::new(),
            });
            for h in [h_full, h_strip] {
                if let Ok(mut list) = h.join() {
                    candidates.append(&mut list);
                }
            }
        });

        if is_cancelled() {
            return None;
        }
        if let Some(early) = has_consensus_early_return(candidates) {
            return select_best_candidate(candidates, hints).or(Some(early));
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
                is_cancelled,
            ) {
                return Some(early);
            }
        }
    }

    if is_cancelled() {
        return None;
    }

    // If cursor is likely resting on an icon graphic (no direct hit yet), scan further below rel_y
    let has_direct_strong = candidates.iter().any(|c| c.direct && is_strong_hit(&c.word));
    if !has_direct_strong && (hints.is_desktop || candidates.is_empty()) {
        let by1 = ((rel_y + tuning.below_icon_y1_off).max(0) as u32).min(crop.height());
        let by2 = ((rel_y + tuning.below_icon_y2_off).max(0) as u32).min(crop.height());
        if by2 > by1 + 14 {
            let lower = imageops::crop_imm(crop, 0, by1, crop.width(), by2 - by1).to_image();
            std::thread::scope(|s| {
                let h_lwm = s.spawn(|| {
                    let wm = extract_white_text_mask(&lower, win_p1_scale.max(1));
                    run_windows_ocr_boxes_gray(&wm, win_p1_scale.max(1) as i32)
                        .into_iter()
                        .filter_map(|b| hit_test_below_icon(&b, rel_x, 16))
                        .collect::<Vec<_>>()
                });
                let h_lrgb = s.spawn(|| {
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
