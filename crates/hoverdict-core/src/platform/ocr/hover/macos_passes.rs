use image::RgbImage;

use super::super::macos::run_macos_ocr_boxes;
use super::super::preprocess::{
    binarize_crop_adaptive, encode_png, encode_rgb_png_scaled, extract_color_contrast_crop,
    extract_white_text_mask, preprocess_crop_around,
};
use super::super::word_hit::{
    has_consensus_early_return, hit_test_candidate, select_best_candidate, HitCandidate,
    HoverOcrHints,
};
use super::HoverOcrTuning;
#[allow(clippy::too_many_arguments)]
pub(super) fn run_macos_hover_passes(
    crop: &RgbImage,
    strip_opt: Option<&(RgbImage, i32)>,
    rel_x: i32,
    rel_y: i32,
    tuning: &HoverOcrTuning,
    hints: &HoverOcrHints,
    candidates: &mut Vec<HitCandidate>,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    if is_cancelled() {
        return None;
    }
    let mac_scale: u32 = if tuning.dpi_mult >= 2 { 1 } else { 2 };
    let mac_scale_i = mac_scale as i32;
    std::thread::scope(|s| {
        let h_full = s.spawn(|| {
            let (rgb_png, rw, rh) = encode_rgb_png_scaled(crop, mac_scale);
            run_macos_ocr_boxes(&rgb_png, rw, rh, mac_scale_i)
                .and_then(|b| hit_test_candidate(&b, rel_x, rel_y, tuning.full_hit_tol, 18))
                .map(|mut c| {
                    c.pass_id = 1;
                    c
                })
        });
        let h_strip = s.spawn(|| {
            let (strip, sry) = strip_opt?;
            let (rgb_png2, rw2, rh2) = encode_rgb_png_scaled(strip, mac_scale);
            run_macos_ocr_boxes(&rgb_png2, rw2, rh2, mac_scale_i)
                .and_then(|b| hit_test_candidate(&b, rel_x, *sry, tuning.strip_hit_tol, 18))
                .map(|mut c| {
                    c.pass_id = 2;
                    c
                })
        });
        for h in [h_full, h_strip] {
            if let Ok(Some(c)) = h.join() {
                candidates.push(c);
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
        std::thread::scope(|s| {
            let h_prep = s.spawn(|| {
                let prep = preprocess_crop_around(strip, mac_scale.max(2), rel_x, *sry);
                let prep_png = encode_png(&prep);
                run_macos_ocr_boxes(&prep_png, prep.width(), prep.height(), mac_scale.max(2) as i32)
                    .and_then(|b| hit_test_candidate(&b, rel_x, *sry, tuning.strip_hit_tol, 24))
                    .map(|mut c| {
                        c.pass_id = 3;
                        c
                    })
            });
            let h_cc = s.spawn(|| {
                let cc = extract_color_contrast_crop(strip, mac_scale.max(2), rel_x, *sry);
                let cc_png = encode_png(&cc);
                run_macos_ocr_boxes(&cc_png, cc.width(), cc.height(), mac_scale.max(2) as i32)
                    .and_then(|b| hit_test_candidate(&b, rel_x, *sry, tuning.strip_hit_tol, 22))
                    .map(|mut c| {
                        c.pass_id = 4;
                        c
                    })
            });
            let h_wm = s.spawn(|| {
                let white_mask = extract_white_text_mask(strip, mac_scale);
                let wm_png = encode_png(&white_mask);
                run_macos_ocr_boxes(&wm_png, white_mask.width(), white_mask.height(), mac_scale_i)
                    .and_then(|b| hit_test_candidate(&b, rel_x, *sry, tuning.strip_hit_tol, 20))
                    .map(|mut c| {
                        c.pass_id = 5;
                        c
                    })
            });
            let h_bin = s.spawn(|| {
                let bin_strip = binarize_crop_adaptive(strip, mac_scale);
                let bin_png = encode_png(&bin_strip);
                run_macos_ocr_boxes(&bin_png, bin_strip.width(), bin_strip.height(), mac_scale_i)
                    .and_then(|b| hit_test_candidate(&b, rel_x, *sry, tuning.strip_hit_tol, 14))
                    .map(|mut c| {
                        c.pass_id = 6;
                        c
                    })
            });
            for h in [h_prep, h_cc, h_wm, h_bin] {
                if let Ok(Some(c)) = h.join() {
                    candidates.push(c);
                }
            }
        });
    }

    None
}
