//! Local OCR: interactive area screenshot + dark-mode-aware hover word hit-test.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod preprocess;
mod tesseract;
#[cfg(target_os = "windows")]
mod windows;
mod word_hit;

use image::{imageops, RgbImage};
use regex::Regex;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;

pub use word_hit::HoverOcrHints;

#[cfg(target_os = "macos")]
use macos::{get_macos_ocr_helper, run_macos_ocr, run_macos_ocr_boxes, run_macos_ocr_lines};
#[cfg(target_os = "macos")]
use preprocess::{encode_png, encode_rgb_png_scaled};
use preprocess::{
    binarize_crop_adaptive, encode_pgm, extract_color_contrast_crop, extract_white_text_mask,
    pad_white, preprocess_crop_around, preprocess_crop_f32,
};
use tesseract::{
    parse_tsv, parse_tsv_lines, run_tesseract_lang, run_tesseract_region, tesseract_available,
    tesseract_default_lang,
};
#[cfg(target_os = "windows")]
use windows::{
    run_windows_ocr, run_windows_ocr_boxes_gray, run_windows_ocr_boxes_rgb, run_windows_ocr_lines,
    win_ocr, win_snip,
};
#[cfg(any(target_os = "windows", test))]
use word_hit::{hit_test_below_icon, is_strong_hit, OcrBox};
#[cfg(test)]
use word_hit::{clean_word_token, hit_test, merge_tight_fragments};
use word_hit::{
    has_consensus_early_return, hit_test_candidate, is_cjk, select_best_candidate, HitCandidate,
};
#[allow(dead_code)]
pub fn ocr_word_at_crop_with_hints(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    hints: &HoverOcrHints,
) -> Option<String> {
    ocr_word_at_crop_cancellable(crop, rel_x, rel_y, hints, None)
}

pub fn ocr_word_at_crop_cancellable(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    hints: &HoverOcrHints,
    cancel: Option<(&std::sync::atomic::AtomicU64, u64)>,
) -> Option<String> {
    let is_cancelled = || {
        cancel
            .map(|(seq, gen)| seq.load(std::sync::atomic::Ordering::SeqCst) != gen)
            .unwrap_or(false)
    };
    if crop.width() == 0 || crop.height() == 0 || is_cancelled() {
        return None;
    }

    let mut candidates: Vec<HitCandidate> = Vec::new();

    // Scale vertical strip & hit-test tolerances using the real display DPI scale factor
    // (falling back to width heuristic only when callers leave `dpi_scale` unset).
    let dpi_scale: f32 = if hints.dpi_scale > 0.5 {
        hints.dpi_scale.clamp(1.0, 3.0)
    } else if crop.width() >= 640 {
        2.0
    } else {
        1.0
    };
    #[allow(unused_variables)]
    let dpi_mult: i32 = dpi_scale.round().max(1.0) as i32;
    let strip_half_h = (28.0 * dpi_scale).round() as i32;

    // Tight single-line strip around rel_y
    let sy1 = ((rel_y - strip_half_h).max(0) as u32).min(crop.height());
    let sy2 = ((rel_y + strip_half_h).max(0) as u32).min(crop.height());
    let strip_opt = if sy2 > sy1 + 14 && sy1 < crop.height() {
        let strip = imageops::crop_imm(crop, 0, sy1, crop.width(), sy2 - sy1).to_image();
        Some((strip, rel_y - sy1 as i32))
    } else {
        None
    };

    // Windows native WinRT OCR (parallel multi-pass + per-language local hit-test + consensus voting)
    #[cfg(target_os = "windows")]
    {
        let collect_hits = |sets: Vec<Vec<OcrBox>>,
                            rx: i32,
                            ry: i32,
                            tol: i32,
                            weight: i32,
                            pass_id: u8|
         -> Vec<HitCandidate> {
            sets.into_iter()
                .filter_map(|b| {
                    hit_test_candidate(&b, rx, ry, tol, weight).map(|mut c| {
                        c.pass_id = pass_id;
                        c
                    })
                })
                .collect()
        };

        let win_full_tol = (8.0 * dpi_scale).round() as i32;
        let win_strip_tol = (10.0 * dpi_scale).round() as i32;
        let win_p1_scale: u32 = if dpi_scale >= 1.75 { 1 } else { 2 };
        let win_p2_scale: u32 = if dpi_scale >= 1.75 { 2 } else { 3 };

        if hints.is_desktop {
            // Desktop wallpaper / icon labels: prioritize white-text mask in parallel
            std::thread::scope(|s| {
                let h_full = s.spawn(|| {
                    collect_hits(
                        run_windows_ocr_boxes_rgb(crop, win_p1_scale),
                        rel_x,
                        rel_y,
                        win_full_tol,
                        10,
                        1,
                    )
                });
                let h_wm3 = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => {
                        let wm = extract_white_text_mask(strip, win_p2_scale);
                        collect_hits(
                            run_windows_ocr_boxes_gray(&wm, win_p2_scale as i32),
                            rel_x,
                            *sry,
                            win_strip_tol,
                            28,
                            2,
                        )
                    }
                    None => Vec::new(),
                });
                let h_wm2 = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => {
                        let wm = extract_white_text_mask(strip, win_p1_scale.max(1));
                        collect_hits(
                            run_windows_ocr_boxes_gray(&wm, win_p1_scale.max(1) as i32),
                            rel_x,
                            *sry,
                            win_strip_tol,
                            24,
                            3,
                        )
                    }
                    None => Vec::new(),
                });
                let h_bin = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => {
                        let bin = binarize_crop_adaptive(strip, win_p1_scale.max(1));
                        collect_hits(
                            run_windows_ocr_boxes_gray(&bin, win_p1_scale.max(1) as i32),
                            rel_x,
                            *sry,
                            win_strip_tol,
                            14,
                            4,
                        )
                    }
                    None => Vec::new(),
                });

                let h_strip_rgb = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => collect_hits(
                        run_windows_ocr_boxes_rgb(strip, win_p2_scale),
                        rel_x,
                        *sry,
                        win_strip_tol,
                        26,
                        5,
                    ),
                    None => Vec::new(),
                });

                for h in [h_wm3, h_wm2, h_strip_rgb, h_bin, h_full] {
                    if let Ok(mut list) = h.join() {
                        candidates.append(&mut list);
                    }
                }
            });
        } else {
            // Normal UI: Phase 1 runs full RGB + strip RGB in parallel across installed languages.
            // Return immediately only when >= 2 distinct passes agree on a clean word.
            std::thread::scope(|s| {
                let h_full = s.spawn(|| {
                    collect_hits(
                        run_windows_ocr_boxes_rgb(crop, win_p1_scale),
                        rel_x,
                        rel_y,
                        win_full_tol,
                        18,
                        1,
                    )
                });
                let h_strip = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => collect_hits(
                        run_windows_ocr_boxes_rgb(strip, win_p1_scale),
                        rel_x,
                        *sry,
                        win_strip_tol,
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
            if let Some(early) = has_consensus_early_return(&candidates) {
                return select_best_candidate(&candidates, hints).or(Some(early));
            }

            // Phase 2: Low-contrast / colored syntax / tiny or oversized font / dark-mode fallback passes in parallel
            if let Some((ref strip, sry)) = strip_opt {
                std::thread::scope(|s| {
                    let h_cc = s.spawn(|| {
                        let cc = extract_color_contrast_crop(strip, win_p2_scale, rel_x, sry);
                        collect_hits(
                            run_windows_ocr_boxes_gray(&cc, win_p2_scale as i32),
                            rel_x,
                            sry,
                            win_strip_tol,
                            24,
                            3,
                        )
                    });
                    let h_rgb3 = s.spawn(|| {
                        collect_hits(
                            run_windows_ocr_boxes_rgb(strip, win_p2_scale),
                            rel_x,
                            sry,
                            win_strip_tol,
                            22,
                            4,
                        )
                    });
                    let h_full1 = s.spawn(|| {
                        let alt_scale = if win_p1_scale == 1 { 2 } else { 1 };
                        collect_hits(
                            run_windows_ocr_boxes_rgb(crop, alt_scale),
                            rel_x,
                            rel_y,
                            (12.0 * dpi_scale).round() as i32,
                            18,
                            5,
                        )
                    });
                    let h_wm3 = s.spawn(|| {
                        let wm = extract_white_text_mask(strip, win_p2_scale);
                        collect_hits(
                            run_windows_ocr_boxes_gray(&wm, win_p2_scale as i32),
                            rel_x,
                            sry,
                            win_strip_tol,
                            22,
                            6,
                        )
                    });
                    let h_wm2 = s.spawn(|| {
                        let wm = extract_white_text_mask(strip, win_p1_scale.max(1));
                        collect_hits(
                            run_windows_ocr_boxes_gray(&wm, win_p1_scale.max(1) as i32),
                            rel_x,
                            sry,
                            win_strip_tol,
                            20,
                            7,
                        )
                    });
                    let h_bin = s.spawn(|| {
                        let bin = binarize_crop_adaptive(strip, win_p1_scale.max(1));
                        collect_hits(
                            run_windows_ocr_boxes_gray(&bin, win_p1_scale.max(1) as i32),
                            rel_x,
                            sry,
                            win_strip_tol,
                            14,
                            8,
                        )
                    });

                    let h_prep = s.spawn(|| {
                        let prep = preprocess_crop_around(strip, win_p2_scale, rel_x, sry);
                        collect_hits(
                            run_windows_ocr_boxes_gray(&prep, win_p2_scale as i32),
                            rel_x,
                            sry,
                            win_strip_tol,
                            26,
                            9,
                        )
                    });
                    let h_full_cc = s.spawn(|| {
                        let cc = extract_color_contrast_crop(crop, win_p1_scale, rel_x, rel_y);
                        collect_hits(
                            run_windows_ocr_boxes_gray(&cc, win_p1_scale as i32),
                            rel_x,
                            rel_y,
                            (12.0 * dpi_scale).round() as i32,
                            20,
                            10,
                        )
                    });

                    for h in [h_prep, h_cc, h_rgb3, h_full1, h_full_cc, h_wm3, h_wm2, h_bin] {
                        if let Ok(mut list) = h.join() {
                            candidates.append(&mut list);
                        }
                    }
                });
            }
        }

        if is_cancelled() {
            return None;
        }

        // If cursor is likely resting on an icon graphic (no direct hit yet), scan further below rel_y
        let has_direct_strong = candidates.iter().any(|c| c.direct && is_strong_hit(&c.word));
        if !has_direct_strong && (hints.is_desktop || candidates.is_empty()) {
            let by1 = ((rel_y + (8.0 * dpi_scale).round() as i32).max(0) as u32).min(crop.height());
            let by2 = ((rel_y + (74.0 * dpi_scale).round() as i32).max(0) as u32).min(crop.height());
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
    }

    // macOS Vision OCR (parallel passes + consensus voting)
    #[cfg(target_os = "macos")]
    {
        let mac_scale: u32 = if dpi_mult >= 2 { 1 } else { 2 };
        let mac_scale_i = mac_scale as i32;
        let full_tol = 8 * dpi_mult;
        let strip_tol = 10 * dpi_mult;
        std::thread::scope(|s| {
            let h_full = s.spawn(|| {
                let (rgb_png, rw, rh) = encode_rgb_png_scaled(crop, mac_scale);
                run_macos_ocr_boxes(&rgb_png, rw, rh, mac_scale_i)
                    .and_then(|b| hit_test_candidate(&b, rel_x, rel_y, full_tol, 18))
                    .map(|mut c| {
                        c.pass_id = 1;
                        c
                    })
            });
            let h_strip = s.spawn(|| {
                let (strip, sry) = strip_opt.as_ref()?;
                let (rgb_png2, rw2, rh2) = encode_rgb_png_scaled(strip, mac_scale);
                run_macos_ocr_boxes(&rgb_png2, rw2, rh2, mac_scale_i)
                    .and_then(|b| hit_test_candidate(&b, rel_x, *sry, strip_tol, 18))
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

        if let Some(early) = has_consensus_early_return(&candidates) {
            return select_best_candidate(&candidates, hints).or(Some(early));
        }

        if let Some((ref strip, sry)) = strip_opt {
            std::thread::scope(|s| {
                let h_prep = s.spawn(|| {
                    let prep = preprocess_crop_around(strip, mac_scale.max(2), rel_x, sry);
                    let prep_png = encode_png(&prep);
                    run_macos_ocr_boxes(&prep_png, prep.width(), prep.height(), mac_scale.max(2) as i32)
                        .and_then(|b| hit_test_candidate(&b, rel_x, sry, strip_tol, 24))
                        .map(|mut c| {
                            c.pass_id = 3;
                            c
                        })
                });
                let h_cc = s.spawn(|| {
                    let cc = extract_color_contrast_crop(strip, mac_scale.max(2), rel_x, sry);
                    let cc_png = encode_png(&cc);
                    run_macos_ocr_boxes(&cc_png, cc.width(), cc.height(), mac_scale.max(2) as i32)
                        .and_then(|b| hit_test_candidate(&b, rel_x, sry, strip_tol, 22))
                        .map(|mut c| {
                            c.pass_id = 4;
                            c
                        })
                });
                let h_wm = s.spawn(|| {
                    let white_mask = extract_white_text_mask(strip, mac_scale);
                    let wm_png = encode_png(&white_mask);
                    run_macos_ocr_boxes(&wm_png, white_mask.width(), white_mask.height(), mac_scale_i)
                        .and_then(|b| hit_test_candidate(&b, rel_x, sry, strip_tol, 20))
                        .map(|mut c| {
                            c.pass_id = 5;
                            c
                        })
                });
                let h_bin = s.spawn(|| {
                    let bin_strip = binarize_crop_adaptive(strip, mac_scale);
                    let bin_png = encode_png(&bin_strip);
                    run_macos_ocr_boxes(&bin_png, bin_strip.width(), bin_strip.height(), mac_scale_i)
                        .and_then(|b| hit_test_candidate(&b, rel_x, sry, strip_tol, 14))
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
    }

    if let Some(early) = has_consensus_early_return(&candidates) {
        return select_best_candidate(&candidates, hints).or(Some(early));
    }

    // Tesseract path (primary on Linux; cached-availability fallback on Windows/macOS so
    // systems without tesseract never spawn failed processes or waste PNG encoding).
    // Always add a white border (pad=12), use local-polarity preprocessing around the cursor,
    // and combine a tight single-line band (--psm 7) with medium-strip (--psm 6), adaptive
    // binarization, and sparse-text full-crop (--psm 11) passes.
    if tesseract_available() && (candidates.is_empty() || cfg!(target_os = "linux")) {
        const PAD: u32 = 12;
        let def_lang = tesseract_default_lang();
        let tess_tol = 10 * dpi_mult;
        let full_tol = 8 * dpi_mult;

        // Focused narrow single-line band around the cursor so adjacent lines above/below
        // don't bleed into Tesseract `--psm 7` (single text line mode).
        let tight_opt = {
            let tx1 = ((rel_x - 160 * dpi_mult).max(0) as u32).min(crop.width());
            let tx2 = ((rel_x + 160 * dpi_mult).max(0) as u32).min(crop.width());
            let ty1 = ((rel_y - 18 * dpi_mult).max(0) as u32).min(crop.height());
            let ty2 = ((rel_y + 18 * dpi_mult).max(0) as u32).min(crop.height());
            if tx2 > tx1 + 20 && ty2 > ty1 + 10 {
                let sub = imageops::crop_imm(crop, tx1, ty1, tx2 - tx1, ty2 - ty1).to_image();
                Some((sub, rel_x - tx1 as i32, rel_y - ty1 as i32))
            } else {
                None
            }
        };

        let tess_scale: u32 = if dpi_mult >= 2 { 2 } else { 3 };
        let tess_scale_i = tess_scale as i32;

        // Pre-encode tight & strip PGMs once so `eng` and `chi_sim+eng` share the exact same
        // preprocessed bytes with zero PNG compression overhead.
        let tight_png: Option<(Vec<u8>, i32, i32)> = tight_opt.as_ref().map(|(sub, rx, ry)| {
            let proc_img = pad_white(&preprocess_crop_around(sub, tess_scale, *rx, *ry), PAD);
            (encode_pgm(&proc_img), *rx, *ry)
        });
        let strip_png: Option<(Vec<u8>, i32)> = strip_opt.as_ref().map(|(strip, sry)| {
            let proc2 = pad_white(&preprocess_crop_around(strip, tess_scale, rel_x, *sry), PAD);
            (encode_pgm(&proc2), *sry)
        });

        // Phase 1: fast tight single-line (--psm 7) + medium strip (--psm 6) in parallel.
        // Pure-`eng` passes require higher confidence (>= 45) so they never hallucinate
        // low-confidence ASCII words over Chinese text; `chi_sim+eng` gets priority weight.
        std::thread::scope(|s| {
            let h_tight_eng = s.spawn(|| {
                let (png, rx, ry) = tight_png.as_ref()?;
                let tsv = run_tesseract_lang(png, "eng", "7", true)?;
                let boxes = parse_tsv(&tsv, tess_scale_i, PAD as i32, 45.0);
                hit_test_candidate(&boxes, *rx, *ry, tess_tol, 20).map(|mut c| {
                    c.pass_id = 1;
                    c
                })
            });
            let h_tight_def = s.spawn(|| {
                if def_lang == "eng" {
                    return None;
                }
                let (png, rx, ry) = tight_png.as_ref()?;
                let tsv = run_tesseract_lang(png, def_lang, "7", true)?;
                let boxes = parse_tsv(&tsv, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes, *rx, *ry, tess_tol, 24).map(|mut c| {
                    c.pass_id = 1;
                    c
                })
            });
            let h_strip_eng = s.spawn(|| {
                let (png2, sry) = strip_png.as_ref()?;
                let tsv2 = run_tesseract_lang(png2, "eng", "6", true)?;
                let boxes2 = parse_tsv(&tsv2, tess_scale_i, PAD as i32, 45.0);
                hit_test_candidate(&boxes2, rel_x, *sry, tess_tol, 18).map(|mut c| {
                    c.pass_id = 2;
                    c
                })
            });
            let h_strip_def = s.spawn(|| {
                if def_lang == "eng" {
                    return None;
                }
                let (png2, sry) = strip_png.as_ref()?;
                let tsv2 = run_tesseract_lang(png2, def_lang, "6", true)?;
                let boxes2 = parse_tsv(&tsv2, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes2, rel_x, *sry, tess_tol, 22).map(|mut c| {
                    c.pass_id = 2;
                    c
                })
            });

            for h in [h_tight_eng, h_tight_def, h_strip_eng, h_strip_def] {
                if let Ok(Some(c)) = h.join() {
                    candidates.push(c);
                }
            }
        });

        if let Some(early) = has_consensus_early_return(&candidates) {
            return select_best_candidate(&candidates, hints).or(Some(early));
        }

        // Phase 2: color-distance contrast + adaptive binarization + white-text mask + sparse full-crop (--psm 11)
        let full_scale: u32 = if dpi_mult >= 2 { 1 } else { 2 };
        let full_png = encode_pgm(&pad_white(
            &preprocess_crop_around(crop, full_scale, rel_x, rel_y),
            PAD,
        ));
        std::thread::scope(|s| {
            let h_cc = s.spawn(|| {
                let (strip, sry) = strip_opt.as_ref()?;
                let cc = pad_white(
                    &extract_color_contrast_crop(strip, tess_scale, rel_x, *sry),
                    PAD,
                );
                let cc_png = encode_pgm(&cc);
                let tsv_cc = run_tesseract_lang(&cc_png, def_lang, "6", true)?;
                let boxes_cc = parse_tsv(&tsv_cc, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes_cc, rel_x, *sry, tess_tol, 24).map(|mut c| {
                    c.pass_id = 3;
                    c
                })
            });
            let h_bin = s.spawn(|| {
                let (strip, sry) = strip_opt.as_ref()?;
                let bin = pad_white(&binarize_crop_adaptive(strip, tess_scale), PAD);
                let bin_png = encode_pgm(&bin);
                let tsv_bin = run_tesseract_lang(&bin_png, def_lang, "6", true)?;
                let boxes_bin = parse_tsv(&tsv_bin, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes_bin, rel_x, *sry, tess_tol, 20).map(|mut c| {
                    c.pass_id = 4;
                    c
                })
            });
            let h_wm = s.spawn(|| {
                let (strip, sry) = strip_opt.as_ref()?;
                let wm2 = pad_white(&extract_white_text_mask(strip, tess_scale), PAD);
                let wm2_png = encode_pgm(&wm2);
                let tsv_wm = run_tesseract_lang(&wm2_png, def_lang, "6", true)?;
                let boxes_wm = parse_tsv(&tsv_wm, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes_wm, rel_x, *sry, tess_tol, 18).map(|mut c| {
                    c.pass_id = 5;
                    c
                })
            });
            let h_full_eng = s.spawn(|| {
                let tsv = run_tesseract_lang(&full_png, "eng", "11", true)?;
                let boxes = parse_tsv(&tsv, full_scale as i32, PAD as i32, 45.0);
                hit_test_candidate(&boxes, rel_x, rel_y, full_tol, 16).map(|mut c| {
                    c.pass_id = 6;
                    c
                })
            });
            let h_full_def = s.spawn(|| {
                if def_lang == "eng" {
                    return None;
                }
                let tsv = run_tesseract_lang(&full_png, def_lang, "11", true)?;
                let boxes = parse_tsv(&tsv, full_scale as i32, PAD as i32, 15.0);
                hit_test_candidate(&boxes, rel_x, rel_y, full_tol, 20).map(|mut c| {
                    c.pass_id = 6;
                    c
                })
            });

            for h in [h_cc, h_bin, h_wm, h_full_eng, h_full_def] {
                if let Ok(Some(c)) = h.join() {
                    candidates.push(c);
                }
            }
        });
    }

    select_best_candidate(&candidates, hints)
}

pub fn clean_ocr_text(raw: &str) -> String {
    static CJK_SP_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"([\u{4e00}-\u{9fff}])\s+([\u{4e00}-\u{9fff}])").unwrap());

    let s = crate::core::text::sanitize_extracted_text(&raw.replace("\r\n", "\n"));
    if s.is_empty() {
        return s;
    }
    // Remove stray spaces between CJK chars
    let mut cur = s;
    for _ in 0..3 {
        let next = CJK_SP_RE.replace_all(&cur, "$1$2").to_string();
        if next == cur {
            break;
        }
        cur = next;
    }
    cur.trim().to_string()
}

/// Heuristic readability score used to choose between language engines (e.g. `en-GB`
/// vs `zh-Hans-CN` on Windows) and between raw vs preprocessed OCR passes.
fn score_ocr_text(text: &str) -> i32 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return i32::MIN / 4;
    }
    let cjk_count = trimmed.chars().filter(|&c| is_cjk(c)).count();
    let ascii_alpha_count = trimmed.chars().filter(|c| c.is_ascii_alphabetic()).count();
    // When a predominantly English paragraph has a handful of stray CJK characters
    // (e.g. zh-Hans OCR misreading underlined blue links as "阡", "旦", "飞"), penalize them
    // instead of rewarding them as valid Chinese.
    let stray_cjk_in_english =
        ascii_alpha_count >= 20 && cjk_count > 0 && cjk_count * 10 < ascii_alpha_count;

    let mut score: i32 = 0;
    for ch in trimmed.chars() {
        if is_cjk(ch) {
            score += if stray_cjk_in_english { -12 } else { 4 };
        } else if ch.is_ascii_alphabetic() {
            score += 2;
        } else if ch.is_ascii_digit() {
            score += 1;
        } else if ch.is_whitespace() {
            // Do NOT reward whitespace: zh-Hans OCR frequently splits English words
            // ("di rectory", "ca n", "m ust") and must not earn extra points for stray spaces.
            score += 0;
        } else if matches!(
            ch,
            '.' | ',' | '!' | '?' | ';' | ':' | '-' | '\'' | '"' | '(' | ')' | '/' | '，' | '。'
                | '！' | '？' | '：' | '；' | '（' | '）' | '、' | '•' | '·'
        ) {
            score += 0;
        } else if ('\u{00c0}'..='\u{024f}').contains(&ch) {
            // Latin-extended diacritics (e.g. Ä, ï, ß) are a classic sign of an English
            // OCR engine misreading CJK strokes as garbled Latin.
            score -= 6;
        } else {
            score -= 4;
        }
    }

    // Penalize mixed digit/letter/symbol soup tokens and classic zh-Hans English OCR artifacts
    // (e.g. "tO", "dO", "Of", "nOt", "t0", "0f", stray single-letter fragments "m", "n", "h").
    for raw_tok in trimmed.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '.' | ',' | '!' | '?' | ';' | ':' | '"' | '\'' | '(' | ')' | '[' | ']'));
        if tok.is_empty() {
            continue;
        }
        let has_alpha = tok.chars().any(|c| c.is_ascii_alphabetic());
        let has_digit = tok.chars().any(|c| c.is_ascii_digit());
        let has_weird = tok.chars().any(|c| {
            ('\u{00c0}'..='\u{024f}').contains(&c)
                || matches!(
                    c,
                    '|' | ')' | '(' | ']' | '[' | '_' | '"' | '`' | '%' | '℃' | '《' | '》'
                )
        });
        if has_alpha && has_weird {
            score -= 10;
        }
        if has_alpha && has_digit && tok.len() >= 2 {
            score -= if tok.len() <= 3 { 10 } else { 4 };
        }
        if tok.is_ascii() {
            let b = tok.as_bytes();
            // Stray single ASCII letter fragment (not 'a', 'A', 'I')
            if b.len() == 1 && b[0].is_ascii_alphabetic() && !matches!(b[0], b'a' | b'A' | b'I') {
                score -= 12;
            }
            // Lowercase immediately followed by uppercase (e.g. "tO", "dO", "itO", "nOt")
            if b.windows(2)
                .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
            {
                score -= 10;
            }
            // Classic zh-Hans mis-capitalized "Of" in the middle of a sentence
            if tok == "Of" {
                score -= 6;
            }
        }
    }
    score
}

fn looks_garbled_latin(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let total = trimmed.chars().filter(|c| !c.is_whitespace()).count().max(1);
    let weird = trimmed
        .chars()
        .filter(|&c| {
            ('\u{00c0}'..='\u{024f}').contains(&c)
                || (!c.is_ascii_alphanumeric() && !is_cjk(c) && !c.is_whitespace())
        })
        .count();
    if weird * 4 >= total || score_ocr_text(trimmed) < (total as i32) {
        return true;
    }
    // Single-token OCR garbage checks (e.g. English OCR misreading adjacent CJK as
    // "Forbric0F" or "fié5modloaderiELiquidBounce%ßjJClQö70").
    if !trimmed.chars().any(|c| c.is_whitespace()) && !trimmed.chars().any(is_cjk) {
        let alpha_cnt = trimmed.chars().filter(|c| c.is_ascii_alphabetic()).count();
        let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
        let has_diacritic = trimmed.chars().any(|c| ('\u{00c0}'..='\u{024f}').contains(&c));
        if alpha_cnt >= 2 && weird >= 2 {
            return true;
        }
        if alpha_cnt >= 2 && has_diacritic && (has_digit || weird >= 2) {
            return true;
        }
        // Digit immediately followed by an uppercase ASCII letter inside a word (e.g. "Forbric0F")
        if alpha_cnt >= 3
            && has_digit
            && trimmed
                .as_bytes()
                .windows(2)
                .any(|w| w[0].is_ascii_digit() && w[1].is_ascii_uppercase())
        {
            return true;
        }
    }
    false
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrBlock {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

fn starts_with_list_marker(s: &str) -> bool {
    let t = s.trim_start();
    let mut chars = t.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if matches!(
        first,
        '•' | '·' | '▪' | '▫' | '▸' | '►' | '◦' | '○' | '●' | '☐' | '☑' | '✓' | '✔' | '✗' | '✘'
    ) {
        return true;
    }
    if matches!(first, '-' | '*' | '+') && chars.next().map(|c| c == ' ').unwrap_or(false) {
        return true;
    }
    // Numbered or lettered option prefix like "1. ", "2) ", "(1) ", "A. ", "B) "
    if first.is_ascii_digit() {
        let rest = t.trim_start_matches(|c: char| c.is_ascii_digit());
        if rest.starts_with(". ") || rest.starts_with(") ") || rest.starts_with("、") {
            return true;
        }
    }
    if first.is_ascii_alphabetic() {
        let after = &t[first.len_utf8()..];
        if after.starts_with(". ") || after.starts_with(") ") {
            return true;
        }
    }
    if first == '(' {
        let after = &t[1..];
        let digits = after.trim_start_matches(|c: char| c.is_ascii_digit());
        if digits.len() < after.len() && digits.starts_with(')') {
            return true;
        }
    }
    false
}

/// Group OCR text lines into visual paragraphs / UI sections / options based on
/// vertical spacing, horizontal alignment, and font height similarity.
fn group_lines_into_blocks(mut lines: Vec<OcrBlock>) -> Vec<OcrBlock> {
    lines.retain(|l| !l.text.trim().is_empty() && l.w > 0 && l.h > 0);
    if lines.len() <= 1 {
        return lines;
    }
    lines.sort_by_key(|l| (l.y, l.x));

    struct AccBlock {
        text: String,
        x: i32,
        y: i32,
        right: i32,
        bottom: i32,
        last_line_h: i32,
        last_line_w: i32,
        line_count: usize,
    }

    let mut accs: Vec<AccBlock> = Vec::new();
    for line in lines {
        let line_right = line.x + line.w;
        let line_bottom = line.y + line.h;
        let line_is_list = starts_with_list_marker(&line.text);
        let mut merged = false;

        // Try to attach to the most recent compatible block above
        if !line_is_list {
            for b in accs.iter_mut().rev() {
                let gap_y = line.y - b.bottom;
                let ref_h = b.last_line_h.max(line.h).max(12);
                // Reject lines that significantly overlap vertically (same horizontal row / columns)
                // and lines separated by more than ~82% of line height (supports 1.5-1.75x web line-height).
                let y_close = gap_y >= -(ref_h / 4) && gap_y <= (ref_h * 82) / 100;
                if !y_close {
                    continue;
                }
                let x_overlap = line_right.min(b.right) - line.x.max(b.x);
                if x_overlap <= 0 {
                    continue;
                }
                let left_aligned = (line.x - b.x).abs() <= ((ref_h * 3) / 2).max(24);
                let similar_h =
                    line.h * 100 <= b.last_line_h * 130 && b.last_line_h * 100 <= line.h * 130;
                if !similar_h {
                    continue;
                }
                // Keep short standalone vertical UI labels / menu items separate (e.g. "File" / "Edit")
                let both_short_labels = b.line_count == 1
                    && b.last_line_w < ref_h * 6
                    && line.w < ref_h * 6
                    && gap_y > (ref_h * 25) / 100;
                if both_short_labels {
                    continue;
                }
                // Respect paragraph breaks when the previous line clearly ended a sentence early
                let prev_ended_short = b.line_count >= 2
                    && b.last_line_w * 100 < (b.right - b.x) * 72
                    && b.text
                        .trim_end()
                        .ends_with(['.', '!', '?', '。', '！', '？'])
                    && gap_y > (ref_h * 25) / 100;
                if prev_ended_short {
                    continue;
                }
                // Require left-alignment OR substantial horizontal overlap (>= 40% of the narrower line)
                let min_w = line.w.min(b.right - b.x).max(1);
                let strong_overlap = x_overlap * 100 >= min_w * 40;
                if left_aligned || strong_overlap {
                    let is_cjk_or_punct = |c: char| {
                        is_cjk(c)
                            || matches!(
                                c,
                                '，' | '。' | '！' | '？' | '；' | '：' | '、' | '（' | '）' | '《'
                                    | '》' | '「' | '」' | '『' | '』' | '【' | '】' | '“' | '”'
                            )
                    };
                    let prev_cjk = b.text.chars().last().map(is_cjk_or_punct).unwrap_or(false);
                    let next_cjk = line.text.chars().next().map(is_cjk_or_punct).unwrap_or(false);
                    if !(prev_cjk && next_cjk) {
                        b.text.push(' ');
                    }
                    b.text.push_str(line.text.trim());
                    b.x = b.x.min(line.x);
                    b.y = b.y.min(line.y);
                    b.right = b.right.max(line_right);
                    b.bottom = b.bottom.max(line_bottom);
                    b.last_line_h = line.h;
                    b.last_line_w = line.w;
                    b.line_count += 1;
                    merged = true;
                    break;
                }
            }
        }
        if !merged {
            accs.push(AccBlock {
                text: line.text.trim().to_string(),
                x: line.x,
                y: line.y,
                right: line_right,
                bottom: line_bottom,
                last_line_h: line.h,
                last_line_w: line.w,
                line_count: 1,
            });
        }
    }

    let mut out: Vec<OcrBlock> = accs
        .into_iter()
        .map(|b| OcrBlock {
            text: clean_ocr_text(&b.text),
            x: b.x,
            y: b.y,
            w: (b.right - b.x).max(1),
            h: (b.bottom - b.y).max(1),
        })
        .filter(|b| !b.text.is_empty())
        .collect();
    out.sort_by_key(|b| (b.y, b.x));
    out
}

/// Perform OCR on an image file and return `(full_text, visual_blocks, img_w, img_h)`
/// so in-place overlay translation can replace each paragraph/option/section individually.
pub fn ocr_image_blocks(path: &PathBuf) -> Result<(String, Vec<OcrBlock>, u32, u32), String> {
    #[cfg(target_os = "windows")]
    if let Some((lines, w, h)) = run_windows_ocr_lines(path) {
        let blocks = group_lines_into_blocks(lines);
        if !blocks.is_empty() {
            let full = blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return Ok((full, blocks, w, h));
        }
    }

    #[cfg(target_os = "macos")]
    if let Some((lines, w, h)) = run_macos_ocr_lines(path) {
        let blocks = group_lines_into_blocks(lines);
        if !blocks.is_empty() {
            let full = blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return Ok((full, blocks, w, h));
        }
    }

    let img = image::open(path).map_err(|e| e.to_string())?.to_rgb8();
    let (ow, oh) = img.dimensions();
    // Upscale 1x screen captures so small 11-13px UI/web fonts reach ~20-26px glyph height
    // that Tesseract 5 expects, using 1.5x for large captures to keep OCR fast (~1.5s).
    let scale: f32 = if ow.min(oh) < 180 && ow.max(oh) < 900 {
        3.0
    } else if ow.max(oh) <= 900 {
        2.0
    } else if ow.max(oh) <= 1900 && ow.min(oh) < 1200 {
        1.5
    } else {
        1.0
    };
    let gray = pad_white(&preprocess_crop_f32(&img, scale), 12);
    let pgm = encode_pgm(&gray);
    // Prefer --psm 3 (automatic page segmentation) so multi-column layouts, tables, and
    // UI dialogs stay cleanly separated; fall back to --psm 6 if --psm 3 finds no lines.
    let mut lines = run_tesseract_region(&pgm, "3", true)
        .map(|tsv| parse_tsv_lines(&tsv, scale, 12))
        .unwrap_or_default();
    if lines.is_empty() {
        let tsv = run_tesseract_region(&pgm, "6", true)
            .ok_or_else(|| "Tesseract OCR 失败，请确认已安装 tesseract-ocr".to_string())?;
        lines = parse_tsv_lines(&tsv, scale, 12);
    }
    let blocks = group_lines_into_blocks(lines);
    let full = blocks
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok((full, blocks, ow.max(1), oh.max(1)))
}

pub fn ocr_image_file(path: &PathBuf) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    if let Some(raw) = run_windows_ocr(path) {
        return Ok(clean_ocr_text(&raw));
    }

    #[cfg(target_os = "macos")]
    if let Some(raw) = run_macos_ocr(path) {
        return Ok(clean_ocr_text(&raw));
    }

    let img = image::open(path).map_err(|e| e.to_string())?.to_rgb8();
    let (ow, oh) = img.dimensions();
    let scale: f32 = if ow.min(oh) < 180 && ow.max(oh) < 900 {
        3.0
    } else if ow.max(oh) <= 900 {
        2.0
    } else if ow.max(oh) <= 1900 && ow.min(oh) < 1200 {
        1.5
    } else {
        1.0
    };
    let gray = pad_white(&preprocess_crop_f32(&img, scale), 12);
    let pgm = encode_pgm(&gray);
    let raw = run_tesseract_region(&pgm, "3", false)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| run_tesseract_region(&pgm, "6", false))
        .ok_or_else(|| "Tesseract OCR 失败，请确认已安装 tesseract-ocr".to_string())?;
    Ok(clean_ocr_text(&raw))
}


/// Pre-warm platform OCR engines in the background at startup
/// so the very first screenshot OCR or hover lookup on a fresh install is instant.
pub fn prewarm_ocr() {
    #[cfg(target_os = "windows")]
    {
        win_ocr::prewarm();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = get_macos_ocr_helper();
    }
}


pub struct CapturedArea {
    pub path: PathBuf,
    pub rect: Option<[i32; 4]>,
    pub rect_is_logical: bool,
}

pub async fn capture_interactive_area() -> Option<CapturedArea> {
    #[cfg(target_os = "linux")]
    {
        linux::capture_interactive_area().await
    }

    #[cfg(target_os = "macos")]
    {
        let out = std::env::temp_dir()
            .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
        let status = tokio::task::spawn_blocking({
            let o = out.clone();
            move || Command::new("screencapture").args(["-i", "-x"]).arg(&o).status()
        })
        .await
        .ok()?
        .ok()?;
        if status.success() && out.exists() {
            Some(CapturedArea {
                path: out,
                rect: None,
                rect_is_logical: false,
            })
        } else {
            None
        }
    }

    #[cfg(target_os = "windows")]
    {
        tokio::task::spawn_blocking(win_snip::capture_area)
            .await
            .ok()
            .flatten()
            .map(|(path, rect)| CapturedArea {
                path,
                rect: Some(rect),
                rect_is_logical: false,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strong_hit_rules() {
        assert!(!is_strong_hit("e"));
        assert!(!is_strong_hit("1"));
        assert!(is_strong_hit("Internet"));
        assert!(is_strong_hit("is"));
        assert!(is_strong_hit("译"));
    }

    #[test]
    fn same_line_fallback_rejects_single_latin_noise() {
        let boxes = vec![OcrBox {
            text: "e".into(),
            x: 56,
            y: 100,
            w: 8,
            h: 14,
        }];
        // Outside direct hit tolerance (tol=8), inside 28px same-line fallback
        assert_eq!(hit_test(&boxes, 76, 106, 8), None);
    }

    #[test]
    fn merge_tight_latin_fragments_preserves_word_spaces() {
        let boxes = vec![
            OcrBox {
                text: "Interne".into(),
                x: 10,
                y: 20,
                w: 44,
                h: 14,
            },
            OcrBox {
                text: "t".into(),
                x: 55, // gap = 1px, tiny 1-char fragment -> merges
                y: 20,
                w: 6,
                h: 14,
            },
            OcrBox {
                text: "Cafe".into(),
                x: 65, // gap = 4px (normal word space) -> MUST NOT merge
                y: 20,
                w: 28,
                h: 14,
            },
            OcrBox {
                text: "Menu".into(),
                x: 96, // gap = 3px (tight normal word space) -> MUST NOT merge
                y: 20,
                w: 28,
                h: 14,
            },
        ];
        let merged = merge_tight_fragments(&boxes);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].text, "Internet");
        assert_eq!(merged[1].text, "Cafe");
        assert_eq!(merged[2].text, "Menu");
    }

    #[test]
    fn ocr_score_prefers_chinese_over_garbled_latin() {
        let garbled = "U4Älffi)JIl";
        let chinese = "中文识别测试";
        assert!(looks_garbled_latin(garbled));
        assert!(score_ocr_text(chinese) > score_ocr_text(garbled));
        assert!(score_ocr_text("Hello world") > score_ocr_text(garbled));
    }

    #[test]
    fn clean_word_token_strips_sticky_latin_ocr_noise() {
        assert_eq!(clean_word_token("Internetæ"), "Internet");
        assert_eq!(clean_word_token("COnvet#_"), "COnvet");
        assert_eq!(clean_word_token("ntet•net"), "ntetnet");
        assert_eq!(clean_word_token("convert"), "convert");
        assert_eq!(clean_word_token("中文词"), "中文词");
    }

    #[test]
    fn consensus_voting_prefers_convert_over_fragment_vete() {
        let candidates = vec![
            HitCandidate {
                word: "vete".into(),
                direct: true,
                weight: 10,
                pass_id: 1,
            },
            HitCandidate {
                word: "convert".into(),
                direct: true,
                weight: 28,
                pass_id: 2,
            },
            HitCandidate {
                word: "convert".into(),
                direct: true,
                weight: 24,
                pass_id: 3,
            },
        ];
        assert_eq!(
            select_best_candidate(&candidates, &HoverOcrHints::default()),
            Some("convert".into())
        );
    }

    #[test]
    fn consensus_voting_unifies_l_and_i_and_prefers_internet() {
        let candidates = vec![
            HitCandidate {
                word: "Internee".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
            HitCandidate {
                word: "lnternet".into(),
                direct: true,
                weight: 20,
                pass_id: 2,
            },
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 24,
                pass_id: 3,
            },
        ];
        assert_eq!(
            select_best_candidate(&candidates, &HoverOcrHints::default()),
            Some("Internet".into())
        );
    }

    #[test]
    fn uia_context_words_correct_minor_ocr_typo() {
        let candidates = vec![HitCandidate {
            word: "Internee".into(),
            direct: true,
            weight: 18,
            pass_id: 1,
        }];
        let hints = HoverOcrHints {
            is_desktop: true,
            uia_words: vec!["Internet".into(), "Explorer".into()],
            dpi_scale: 1.0,
        };
        assert_eq!(
            select_best_candidate(&candidates, &hints),
            Some("Internet".into())
        );
    }

    #[test]
    fn early_return_requires_at_least_two_agreeing_passes() {
        let single = vec![HitCandidate {
            word: "vete".into(),
            direct: true,
            weight: 18,
            pass_id: 1,
        }];
        assert_eq!(has_consensus_early_return(&single), None);

        let same_pass = vec![
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
        ];
        assert_eq!(has_consensus_early_return(&same_pass), None);

        let disagree = vec![
            HitCandidate {
                word: "Internee".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 18,
                pass_id: 2,
            },
        ];
        assert_eq!(has_consensus_early_return(&disagree), None);

        let agree = vec![
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 18,
                pass_id: 2,
            },
        ];
        assert_eq!(has_consensus_early_return(&agree), Some("Internet".into()));
    }

    #[test]
    fn white_text_mask_rejects_flat_bright_patch_but_keeps_shadowed_white_text() {
        // 1) Flat bright wallpaper patch (no dark shadow nearby) -> all background (255)
        let flat_bright = RgbImage::from_pixel(30, 20, image::Rgb([240, 240, 240]));
        let mask_flat = extract_white_text_mask(&flat_bright, 1);
        assert!(mask_flat.pixels().all(|p| p.0[0] == 255));

        // 2) White stroke over dark background -> center pixel extracted as black ink (0)
        let mut shadowed = RgbImage::from_pixel(30, 20, image::Rgb([30, 25, 20]));
        for x in 10..20 {
            shadowed.put_pixel(x, 10, image::Rgb([250, 250, 250]));
        }
        let mask_shadowed = extract_white_text_mask(&shadowed, 1);
        assert_eq!(mask_shadowed.get_pixel(15, 10).0[0], 0);
        assert_eq!(mask_shadowed.get_pixel(2, 2).0[0], 255);
    }

    #[test]
    fn hit_test_below_icon_finds_label_under_cursor() {
        let boxes = vec![
            OcrBox {
                text: "Other".into(),
                x: 20,
                y: 25,
                w: 40,
                h: 14,
            },
            OcrBox {
                text: "Antigravity".into(),
                x: 180,
                y: 28,
                w: 70,
                h: 14,
            },
        ];
        let hit = hit_test_below_icon(&boxes, 210, 16);
        assert_eq!(hit.map(|c| c.word), Some("Antigravity".into()));
    }

    #[test]
    fn ocr_score_prefers_clean_english_over_zh_garbled_english() {
        let en = "• The file cannot require authentication. The directory where you upload your HTML file\n\
                  must be available to non-logged-in users. You can test this by trying to visit your file in an\n\
                  incognito window in your browser.";
        let zh = "· The file cannot req uire authentication. The di rectory where you upload your HTML file\n\
                  m ust be available tO non-logged-in users. You ca n test th is by trying tO visit your file in an\n\
                  i ncogn itO window in your browser. 阡 he 《 Q 旦 g 旦旦 tO see.";
        assert!(score_ocr_text(en) > score_ocr_text(zh));
    }

    #[test]
    fn hit_test_prefers_strictly_containing_long_word_over_nearby_short_word() {
        let boxes = vec![
            OcrBox {
                text: "in".into(),
                x: 88,
                y: 50,
                w: 10,
                h: 16,
            },
            OcrBox {
                text: "configuration".into(),
                x: 102,
                y: 50,
                w: 118,
                h: 16,
            },
        ];
        // Cursor at x=106 is strictly inside "configuration" (102..220) and outside "in" (88..98),
        // even though it is closer to the center of "in" (93) than "configuration" (161).
        assert_eq!(hit_test(&boxes, 106, 58, 10), Some("configuration".into()));
    }

    #[test]
    fn hit_test_picks_exact_camelcase_subword() {
        let boxes = vec![OcrBox {
            text: "hoverLookupDelay".into(),
            x: 10,
            y: 20,
            w: 160,
            h: 16,
        }];
        assert_eq!(hit_test(&boxes, 85, 28, 8), Some("Lookup".into()));
    }

    #[test]
    fn color_contrast_separates_isoluminant_colored_text() {
        // Blue stroke on dark gray background with similar luminance
        let mut img = RgbImage::from_pixel(40, 20, image::Rgb([70, 70, 70]));
        for x in 12..28 {
            img.put_pixel(x, 10, image::Rgb([40, 80, 210]));
        }
        let cc = extract_color_contrast_crop(&img, 1, 20, 10);
        assert!(cc.get_pixel(20, 10).0[0] < 40);
        assert!(cc.get_pixel(2, 2).0[0] > 230);
    }

    #[test]
    fn group_lines_separates_cards_and_merges_paragraphs() {
        let lines = vec![
            OcrBlock { text: "Because you joined r/FPGA".into(), x: 60, y: 10, w: 180, h: 16 },
            OcrBlock { text: "What do you guys do at work?".into(), x: 60, y: 30, w: 220, h: 16 },
            OcrBlock { text: "Because you joined r/GeminiAI".into(), x: 60, y: 95, w: 200, h: 16 },
            OcrBlock { text: "Show updates".into(), x: 60, y: 180, w: 90, h: 16 },
        ];
        let blocks = group_lines_into_blocks(lines);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].text, "Because you joined r/FPGA What do you guys do at work?");
        assert_eq!(blocks[1].text, "Because you joined r/GeminiAI");
        assert_eq!(blocks[2].text, "Show updates");
    }

    #[test]
    fn parse_tsv_lines_splits_wide_horizontal_gaps() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   5\t1\t1\t1\t1\t1\t22\t22\t60\t16\t95\tCancel\n\
                   5\t1\t1\t1\t1\t2\t240\t22\t70\t16\t95\tConfirm\n";
        let blocks = parse_tsv_lines(tsv, 1.0, 12);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "Cancel");
        assert_eq!(blocks[0].x, 10);
        assert_eq!(blocks[1].text, "Confirm");
        assert_eq!(blocks[1].x, 228);
    }

    #[test]
    fn group_lines_keeps_list_items_and_columns_separate() {
        let lines = vec![
            OcrBlock { text: "• First option".into(), x: 20, y: 10, w: 120, h: 16 },
            OcrBlock { text: "• Second option".into(), x: 20, y: 30, w: 130, h: 16 },
            OcrBlock { text: "Left col".into(), x: 20, y: 80, w: 70, h: 16 },
            OcrBlock { text: "Right col".into(), x: 220, y: 82, w: 80, h: 16 },
        ];
        let blocks = group_lines_into_blocks(lines);
        assert_eq!(blocks.len(), 4);
    }

    #[test]
    fn group_lines_keeps_short_vertical_menu_labels_separate() {
        let lines = vec![
            OcrBlock { text: "File".into(), x: 10, y: 10, w: 32, h: 16 },
            OcrBlock { text: "Edit".into(), x: 10, y: 33, w: 34, h: 16 },
            OcrBlock { text: "View".into(), x: 10, y: 56, w: 38, h: 16 },
        ];
        let blocks = group_lines_into_blocks(lines);
        assert_eq!(blocks.len(), 3);
    }

    #[test]
    fn hit_test_segments_mixed_cjk_and_latin_token() {
        let boxes = vec![OcrBox {
            text: "点击Download下载".into(),
            x: 0,
            y: 20,
            w: 120,
            h: 16,
        }];
        assert_eq!(hit_test(&boxes, 55, 28, 8), Some("Download".into()));
        assert_eq!(hit_test(&boxes, 10, 28, 8), Some("点击".into()));
        assert_eq!(hit_test(&boxes, 110, 28, 8), Some("下载".into()));
    }

    #[test]
    fn merge_tight_fragments_across_y_bucket_boundary() {
        // y=17 vs y=18 crosses the old y/6 bucket boundary (2 vs 3); must still merge.
        let boxes = vec![
            OcrBox {
                text: "Interne".into(),
                x: 10,
                y: 17,
                w: 44,
                h: 14,
            },
            OcrBox {
                text: "t".into(),
                x: 55,
                y: 18,
                w: 6,
                h: 14,
            },
        ];
        let merged = merge_tight_fragments(&boxes);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].text, "Internet");
    }

    #[test]
    fn hit_test_skips_punctuation_box_and_prefers_strong_word() {
        let boxes = vec![
            OcrBox {
                text: "|".into(),
                x: 50,
                y: 20,
                w: 4,
                h: 16,
            },
            OcrBox {
                text: "hello".into(),
                x: 56,
                y: 20,
                w: 40,
                h: 16,
            },
        ];
        assert_eq!(hit_test(&boxes, 52, 28, 8), Some("hello".into()));
    }

    #[test]
    fn consensus_voting_prefers_distinct_passes_over_single_pass_duplicates() {
        let candidates = vec![
            HitCandidate {
                word: "confi".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
            HitCandidate {
                word: "confi".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
            HitCandidate {
                word: "config".into(),
                direct: true,
                weight: 18,
                pass_id: 2,
            },
            HitCandidate {
                word: "config".into(),
                direct: true,
                weight: 18,
                pass_id: 3,
            },
        ];
        assert_eq!(
            select_best_candidate(&candidates, &HoverOcrHints::default()),
            Some("config".into())
        );
    }

    #[test]
    fn clean_word_token_strips_ui_icons_and_arrows() {
        assert_eq!(clean_word_token("Settings▾"), "Settings");
        assert_eq!(clean_word_token("Next→"), "Next");
        assert_eq!(clean_word_token("HoverDict™"), "HoverDict");
        assert_eq!(clean_word_token("Close×"), "Close");
    }

    #[test]
    fn pad_border_rgb_uses_median_perimeter_color() {
        let dark = RgbImage::from_pixel(10, 10, image::Rgb([24, 28, 36]));
        let padded = preprocess::pad_border_rgb(&dark, 4);
        assert_eq!(padded.dimensions(), (18, 18));
        assert_eq!(padded.get_pixel(0, 0).0, [24, 28, 36]);
    }

    #[test]
    fn mixed_cjk_latin_forbric_beats_en_hallucination_forbric0f() {
        assert!(looks_garbled_latin("Forbric0F"));
        assert!(!looks_garbled_latin("Forbric"));
        assert!(!looks_garbled_latin("LiquidBounce"));

        // 1) Voting layer: clean "Forbric" must beat "Forbric0F" (no false fragment penalty)
        let candidates = vec![
            HitCandidate {
                word: "Forbric".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
            HitCandidate {
                word: "Forbric0F".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
        ];
        assert_eq!(
            select_best_candidate(&candidates, &HoverOcrHints::default()),
            Some("Forbric".into())
        );

        // 2) Geometric CJK-overlap filter drops English box overlapping zh CJK box "听"
        let en_boxes = vec![OcrBox {
            text: "Forbric0F".into(),
            x: 100,
            y: 20,
            w: 75,
            h: 18,
        }];
        let cjk_boxes = vec![OcrBox {
            text: "听".into(),
            x: 155,
            y: 20,
            w: 20,
            h: 18,
        }];
        let kept = word_hit::filter_en_boxes_overlapping_cjk(en_boxes, &cjk_boxes);
        assert!(kept.is_empty());
    }

    #[test]
    fn mixed_cjk_latin_backpo_plus_rt_cjk_merges_to_backport() {
        // zh-Hans splitting "backport你" into ["backpo", "rt你"] must reassemble "backport"
        let boxes = vec![
            OcrBox {
                text: "就可以".into(),
                x: 10,
                y: 20,
                w: 54,
                h: 18,
            },
            OcrBox {
                text: "backpo".into(),
                x: 65,
                y: 20,
                w: 54,
                h: 18,
            },
            OcrBox {
                text: "rt你".into(),
                x: 121, // 2px gap after "backpo"
                y: 20,
                w: 36,
                h: 18,
            },
        ];
        assert_eq!(hit_test(&boxes, 95, 29, 8), Some("backport".into()));
    }

    #[test]
    fn garbled_cjk_en_line_is_rejected_in_favor_of_modloader() {
        let garbled = "fié5modloaderiELiquidBounce%ßjJClQö70";
        assert!(looks_garbled_latin(garbled));
        assert!(!looks_garbled_latin("modloader"));

        let candidates = vec![
            HitCandidate {
                word: garbled.into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
            HitCandidate {
                word: "modloader".into(),
                direct: true,
                weight: 18,
                pass_id: 1,
            },
        ];
        assert_eq!(
            select_best_candidate(&candidates, &HoverOcrHints::default()),
            Some("modloader".into())
        );
    }

    #[test]
    fn white_text_mask_separates_white_label_from_light_wallpaper_around_drop_shadow() {
        // Light blue-gray desktop wallpaper (lum ~193) with dark drop shadow and pure white stroke
        let mut img = RgbImage::from_pixel(40, 24, image::Rgb([185, 195, 205]));
        for x in 12..28 {
            // Drop shadow below/right of white stroke
            img.put_pixel(x, 13, image::Rgb([40, 45, 50]));
            // White text stroke
            img.put_pixel(x, 12, image::Rgb([252, 252, 252]));
        }
        let mask = extract_white_text_mask(&img, 1);
        // White text stroke is black ink (0)
        assert_eq!(mask.get_pixel(20, 12).0[0], 0);
        // Light wallpaper pixel right next to the drop shadow MUST stay white background (255)
        assert_eq!(mask.get_pixel(20, 14).0[0], 255);
        assert_eq!(mask.get_pixel(20, 11).0[0], 255);
    }
}
