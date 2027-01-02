use image::{imageops, RgbImage};

use super::super::preprocess::{
    binarize_crop_adaptive, encode_pgm, extract_color_contrast_crop, extract_white_text_mask,
    pad_white, preprocess_crop_around,
};
use super::super::tesseract::{parse_tsv, run_hover_tsv, tesseract_default_lang};
use super::super::word_hit::{
    has_consensus_early_return, hit_test_candidate, select_best_candidate, HitCandidate,
    HoverOcrHints,
};
use super::HoverOcrTuning;
#[allow(clippy::too_many_arguments)]
pub(super) fn run_tesseract_hover_passes(
    crop: &RgbImage,
    strip_opt: Option<&(RgbImage, i32)>,
    rel_x: i32,
    rel_y: i32,
    tuning: &HoverOcrTuning,
    hints: &HoverOcrHints,
    candidates: &mut Vec<HitCandidate>,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    let pad = tuning.tess_pad;
    let def_lang = tesseract_default_lang();
    let def_min_conf = if def_lang == "eng" {
        tuning.tess_eng_min_conf
    } else {
        tuning.tess_cjk_min_conf
    };
    let tess_tol = tuning.strip_hit_tol;
    let full_tol = tuning.full_hit_tol;

    // Focused narrow single-line band around the cursor so adjacent lines above/below
    // don't bleed into Tesseract `--psm 7` (single text line mode).
    let tight_opt = {
        let tx1 = ((rel_x - tuning.tight_half_w).max(0) as u32).min(crop.width());
        let tx2 = ((rel_x + tuning.tight_half_w).max(0) as u32).min(crop.width());
        let ty1 = ((rel_y - tuning.tight_half_h).max(0) as u32).min(crop.height());
        let ty2 = ((rel_y + tuning.tight_half_h).max(0) as u32).min(crop.height());
        if tx2 > tx1 + 20 && ty2 > ty1 + 10 {
            let sub = imageops::crop_imm(crop, tx1, ty1, tx2 - tx1, ty2 - ty1).to_image();
            Some((sub, tx1 as i32, rel_x - tx1 as i32, rel_y - ty1 as i32))
        } else {
            None
        }
    };

    let tess_scale: u32 = if tuning.dpi_mult >= 2 { 2 } else { 3 };
    let tess_scale_i = tess_scale as i32;

    // Pre-encode tight & strip PGMs once (zero PNG compression overhead).
    let tight_pgm: Option<(Vec<u8>, i32, i32)> = tight_opt.as_ref().map(|(sub, tx1, rx, ry)| {
        let proc_img = pad_white(&preprocess_crop_around(sub, tess_scale, *rx, *ry), pad);
        (encode_pgm(&proc_img), *tx1, *ry)
    });
    let strip_pgm: Option<(Vec<u8>, i32)> = strip_opt.map(|(strip, sry)| {
        let proc2 = pad_white(&preprocess_crop_around(strip, tess_scale, rel_x, *sry), pad);
        (encode_pgm(&proc2), *sry)
    });

    if is_cancelled() {
        return None;
    }
    // Stage 1: run only 2 fast passes in parallel (tight --psm 7 + strip --psm 6).
    // On normal legible UI/web text both agree and trigger immediate consensus early return.
    std::thread::scope(|s| {
        let h_tight = s.spawn(|| {
            if is_cancelled() {
                return None;
            }
            let (pgm, tx1, ry) = tight_pgm.as_ref()?;
            let tsv = run_hover_tsv(pgm, def_lang, "7", is_cancelled)?;
            let mut boxes = parse_tsv(&tsv, tess_scale_i, pad as i32, def_min_conf);
            for b in &mut boxes {
                b.x += *tx1;
            }
            hit_test_candidate(&boxes, rel_x, *ry, tess_tol, 24).map(|mut c| {
                c.pass_id = 1;
                c
            })
        });
        let h_strip = s.spawn(|| {
            if is_cancelled() {
                return None;
            }
            let (pgm2, sry) = strip_pgm.as_ref()?;
            let tsv2 = run_hover_tsv(pgm2, def_lang, "6", is_cancelled)?;
            let boxes2 = parse_tsv(&tsv2, tess_scale_i, pad as i32, def_min_conf);
            hit_test_candidate(&boxes2, rel_x, *sry, tess_tol, 22).map(|mut c| {
                c.pass_id = 2;
                c
            })
        });

        for h in [h_tight, h_strip] {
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

    // Stage 2: low-contrast / mixed-script fallback (capped at 3 parallel passes:
    // optional pure-`eng` tight disambiguation + color-contrast + sparse full-crop).
    let full_scale: u32 = if tuning.dpi_mult >= 2 { 1 } else { 2 };
    let full_pgm = encode_pgm(&pad_white(
        &preprocess_crop_around(crop, full_scale, rel_x, rel_y),
        pad,
    ));
    std::thread::scope(|s| {
        let h_tight_eng = s.spawn(|| {
            if def_lang == "eng" || is_cancelled() {
                return None;
            }
            let (pgm, tx1, ry) = tight_pgm.as_ref()?;
            let tsv = run_hover_tsv(pgm, "eng", "7", is_cancelled)?;
            let mut boxes = parse_tsv(&tsv, tess_scale_i, pad as i32, tuning.tess_eng_min_conf);
            for b in &mut boxes {
                b.x += *tx1;
            }
            hit_test_candidate(&boxes, rel_x, *ry, tess_tol, 20).map(|mut c| {
                c.pass_id = 1;
                c
            })
        });
        let h_cc = s.spawn(|| {
            if is_cancelled() {
                return None;
            }
            let (strip, sry) = strip_opt?;
            let cc = pad_white(
                &extract_color_contrast_crop(strip, tess_scale, rel_x, *sry),
                pad,
            );
            let cc_pgm = encode_pgm(&cc);
            let tsv_cc = run_hover_tsv(&cc_pgm, def_lang, "6", is_cancelled)?;
            let boxes_cc = parse_tsv(&tsv_cc, tess_scale_i, pad as i32, def_min_conf);
            hit_test_candidate(&boxes_cc, rel_x, *sry, tess_tol, 24).map(|mut c| {
                c.pass_id = 3;
                c
            })
        });
        let h_full = s.spawn(|| {
            if is_cancelled() {
                return None;
            }
            let tsv = run_hover_tsv(&full_pgm, def_lang, "11", is_cancelled)?;
            let boxes = parse_tsv(&tsv, full_scale as i32, pad as i32, def_min_conf);
            hit_test_candidate(&boxes, rel_x, rel_y, full_tol, 20).map(|mut c| {
                c.pass_id = 6;
                c
            })
        });

        for h in [h_tight_eng, h_cc, h_full] {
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

    // Stage 3: last-resort binarization & white-text mask only when zero candidates were found
    // (e.g. light wallpaper desktop icons or stylized UI badges).
    if candidates.is_empty() && !is_cancelled() {
        std::thread::scope(|s| {
            let h_bin = s.spawn(|| {
                if is_cancelled() {
                    return None;
                }
                let (strip, sry) = strip_opt?;
                let bin = pad_white(&binarize_crop_adaptive(strip, tess_scale), pad);
                let bin_pgm = encode_pgm(&bin);
                let tsv_bin = run_hover_tsv(&bin_pgm, def_lang, "6", is_cancelled)?;
                let boxes_bin = parse_tsv(&tsv_bin, tess_scale_i, pad as i32, def_min_conf);
                hit_test_candidate(&boxes_bin, rel_x, *sry, tess_tol, 20).map(|mut c| {
                    c.pass_id = 4;
                    c
                })
            });
            let h_wm = s.spawn(|| {
                if is_cancelled() {
                    return None;
                }
                let (strip, sry) = strip_opt?;
                let wm2 = pad_white(&extract_white_text_mask(strip, tess_scale), pad);
                let wm2_pgm = encode_pgm(&wm2);
                let tsv_wm = run_hover_tsv(&wm2_pgm, def_lang, "6", is_cancelled)?;
                let boxes_wm = parse_tsv(&tsv_wm, tess_scale_i, pad as i32, def_min_conf);
                hit_test_candidate(&boxes_wm, rel_x, *sry, tess_tol, 18).map(|mut c| {
                    c.pass_id = 5;
                    c
                })
            });

            for h in [h_bin, h_wm] {
                if let Ok(Some(c)) = h.join() {
                    candidates.push(c);
                }
            }
        });
    }

    None
}
