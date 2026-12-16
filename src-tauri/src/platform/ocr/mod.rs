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
use std::collections::VecDeque;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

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
const HOVER_CROP_CACHE_CAP: usize = 16;
const HOVER_CROP_CACHE_TTL: Duration = Duration::from_secs(15);

type HoverCropCacheEntry = (u64, Instant, Option<String>);

static HOVER_CROP_CACHE: LazyLock<Mutex<VecDeque<HoverCropCacheEntry>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(HOVER_CROP_CACHE_CAP)));

/// Fast FNV-1a spatial fingerprint around `(rel_x, rel_y)` so repeated hovers on the exact
/// same static region hit memory in <1ms without spawning OCR subprocesses.
pub(super) fn crop_hover_fingerprint(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    dpi_scale: f32,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x100000001b3);
    };
    let qx = (rel_x / 3) * 3;
    let qy = (rel_y / 3) * 3;
    mix(crop.width() as u64);
    mix(crop.height() as u64);
    mix(qx as u64);
    mix(qy as u64);
    mix((dpi_scale * 10.0).round() as u64);

    let x0 = (qx - 80).max(0) as u32;
    let x1 = (qx + 80).clamp(0, crop.width() as i32) as u32;
    let y0 = (qy - 28).max(0) as u32;
    let y1 = (qy + 28).clamp(0, crop.height() as i32) as u32;
    let step_x = 4u32;
    let step_y = 2u32;

    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let p = crop.get_pixel(x, y);
            let packed = ((p[0] as u64) << 16) | ((p[1] as u64) << 8) | (p[2] as u64);
            mix(packed);
            x += step_x;
        }
        y += step_y;
    }
    h
}

fn hover_crop_cache_get(fp: u64) -> Option<Option<String>> {
    let mut cache = HOVER_CROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    cache.retain(|(_, ts, _)| now.duration_since(*ts) < HOVER_CROP_CACHE_TTL);
    cache
        .iter()
        .rev()
        .find(|(k, _, _)| *k == fp)
        .map(|(_, _, val)| val.clone())
}

fn hover_crop_cache_put(fp: u64, val: Option<String>) {
    let mut cache = HOVER_CROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|(k, _, _)| *k != fp);
    if cache.len() >= HOVER_CROP_CACHE_CAP {
        cache.pop_front();
    }
    cache.push_back((fp, Instant::now(), val));
}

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

    let cache_fp = if hints.uia_words.is_empty() {
        let fp = crop_hover_fingerprint(crop, rel_x, rel_y, hints.dpi_scale);
        if let Some(hit) = hover_crop_cache_get(fp) {
            return hit;
        }
        Some(fp)
    } else {
        None
    };

    let result = ocr_word_at_crop_inner(crop, rel_x, rel_y, hints, &is_cancelled);
    if let Some(fp) = cache_fp {
        if !is_cancelled() {
            hover_crop_cache_put(fp, result.clone());
        }
    }
    result
}

/// Tunable geometry & hit-test tolerances for hover OCR, scaled by display DPI.
#[allow(dead_code)]
struct HoverOcrTuning {
    /// Display DPI scale factor clamped to `[1.0, 3.0]`.
    dpi_scale: f32,
    /// Rounded integer DPI multiplier (`>= 1`).
    dpi_mult: i32,
    /// Half-height (px) of the horizontal single-line strip cropped around the cursor.
    strip_half_h: i32,
    /// Half-width (px) of the tight band around the cursor for Tesseract `--psm 7`.
    tight_half_w: i32,
    /// Half-height (px) of the tight band around the cursor for Tesseract `--psm 7`.
    tight_half_h: i32,
    /// Cursor-to-word-box tolerance (px) on full-crop OCR passes.
    full_hit_tol: i32,
    /// Cursor-to-word-box tolerance (px) on horizontal strip OCR passes.
    strip_hit_tol: i32,
    /// Relaxed tolerance (px) for large headings / fallback full-crop passes.
    wide_hit_tol: i32,
    /// Vertical offsets (px below cursor) when scanning desktop icon labels beneath an icon.
    below_icon_y1_off: i32,
    below_icon_y2_off: i32,
    /// White border padding (px) around preprocessed PGM images passed to Tesseract.
    tess_pad: u32,
    /// Minimum Tesseract word confidence for pure-English passes (prevents ASCII hallucinations on CJK).
    tess_eng_min_conf: f32,
    /// Minimum Tesseract word confidence for multilingual (`chi_sim+eng`) passes.
    tess_cjk_min_conf: f32,
}

impl HoverOcrTuning {
    fn from_crop_and_hints(crop: &RgbImage, hints: &HoverOcrHints) -> Self {
        let dpi_scale: f32 = if hints.dpi_scale > 0.5 {
            hints.dpi_scale.clamp(1.0, 3.0)
        } else if crop.width() >= 640 {
            2.0
        } else {
            1.0
        };
        let dpi_mult = dpi_scale.round().max(1.0) as i32;
        Self {
            dpi_scale,
            dpi_mult,
            strip_half_h: (28.0 * dpi_scale).round() as i32,
            tight_half_w: 160 * dpi_mult,
            tight_half_h: 18 * dpi_mult,
            full_hit_tol: (8.0 * dpi_scale).round() as i32,
            strip_hit_tol: (10.0 * dpi_scale).round() as i32,
            wide_hit_tol: (12.0 * dpi_scale).round() as i32,
            below_icon_y1_off: (8.0 * dpi_scale).round() as i32,
            below_icon_y2_off: (74.0 * dpi_scale).round() as i32,
            tess_pad: 12,
            tess_eng_min_conf: 45.0,
            tess_cjk_min_conf: 15.0,
        }
    }
}

fn extract_cursor_strip(crop: &RgbImage, rel_y: i32, tuning: &HoverOcrTuning) -> Option<(RgbImage, i32)> {
    let sy1 = ((rel_y - tuning.strip_half_h).max(0) as u32).min(crop.height());
    let sy2 = ((rel_y + tuning.strip_half_h).max(0) as u32).min(crop.height());
    if sy2 > sy1 + 14 && sy1 < crop.height() {
        let strip = imageops::crop_imm(crop, 0, sy1, crop.width(), sy2 - sy1).to_image();
        Some((strip, rel_y - sy1 as i32))
    } else {
        None
    }
}

fn ocr_word_at_crop_inner(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    hints: &HoverOcrHints,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    let tuning = HoverOcrTuning::from_crop_and_hints(crop, hints);
    let strip_opt = extract_cursor_strip(crop, rel_y, &tuning);
    let mut candidates: Vec<HitCandidate> = Vec::new();

    #[cfg(target_os = "windows")]
    if let Some(early) = run_windows_hover_passes(
        crop,
        strip_opt.as_ref(),
        rel_x,
        rel_y,
        &tuning,
        hints,
        &mut candidates,
        is_cancelled,
    ) {
        return Some(early);
    }

    #[cfg(target_os = "macos")]
    if let Some(early) = run_macos_hover_passes(
        crop,
        strip_opt.as_ref(),
        rel_x,
        rel_y,
        &tuning,
        hints,
        &mut candidates,
    ) {
        return Some(early);
    }

    if is_cancelled() {
        return None;
    }
    if let Some(early) = has_consensus_early_return(&candidates) {
        return select_best_candidate(&candidates, hints).or(Some(early));
    }

    if tesseract_available() && (candidates.is_empty() || cfg!(target_os = "linux")) {
        if let Some(early) = run_tesseract_hover_passes(
            crop,
            strip_opt.as_ref(),
            rel_x,
            rel_y,
            &tuning,
            hints,
            &mut candidates,
            is_cancelled,
        ) {
            return Some(early);
        }
    }

    select_best_candidate(&candidates, hints)
}

#[cfg(target_os = "windows")]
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

#[cfg(target_os = "windows")]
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

#[cfg(target_os = "windows")]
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

#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
fn run_windows_hover_passes(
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

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn run_macos_hover_passes(
    crop: &RgbImage,
    strip_opt: Option<&(RgbImage, i32)>,
    rel_x: i32,
    rel_y: i32,
    tuning: &HoverOcrTuning,
    hints: &HoverOcrHints,
    candidates: &mut Vec<HitCandidate>,
) -> Option<String> {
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

#[allow(clippy::too_many_arguments)]
fn run_tesseract_hover_passes(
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
            Some((sub, rel_x - tx1 as i32, rel_y - ty1 as i32))
        } else {
            None
        }
    };

    let tess_scale: u32 = if tuning.dpi_mult >= 2 { 2 } else { 3 };
    let tess_scale_i = tess_scale as i32;

    // Pre-encode tight & strip PGMs once (zero PNG compression overhead).
    let tight_pgm: Option<(Vec<u8>, i32, i32)> = tight_opt.as_ref().map(|(sub, rx, ry)| {
        let proc_img = pad_white(&preprocess_crop_around(sub, tess_scale, *rx, *ry), pad);
        (encode_pgm(&proc_img), *rx, *ry)
    });
    let strip_pgm: Option<(Vec<u8>, i32)> = strip_opt.map(|(strip, sry)| {
        let proc2 = pad_white(&preprocess_crop_around(strip, tess_scale, rel_x, *sry), pad);
        (encode_pgm(&proc2), *sry)
    });

    // Stage 1: run only 2 fast passes in parallel (tight --psm 7 + strip --psm 6).
    // On normal legible UI/web text both agree and trigger immediate consensus early return.
    std::thread::scope(|s| {
        let h_tight = s.spawn(|| {
            let (pgm, rx, ry) = tight_pgm.as_ref()?;
            let tsv = run_tesseract_lang(pgm, def_lang, "7", true)?;
            let boxes = parse_tsv(&tsv, tess_scale_i, pad as i32, def_min_conf);
            hit_test_candidate(&boxes, *rx, *ry, tess_tol, 24).map(|mut c| {
                c.pass_id = 1;
                c
            })
        });
        let h_strip = s.spawn(|| {
            let (pgm2, sry) = strip_pgm.as_ref()?;
            let tsv2 = run_tesseract_lang(pgm2, def_lang, "6", true)?;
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
            if def_lang == "eng" {
                return None;
            }
            let (pgm, rx, ry) = tight_pgm.as_ref()?;
            let tsv = run_tesseract_lang(pgm, "eng", "7", true)?;
            let boxes = parse_tsv(&tsv, tess_scale_i, pad as i32, tuning.tess_eng_min_conf);
            hit_test_candidate(&boxes, *rx, *ry, tess_tol, 20).map(|mut c| {
                c.pass_id = 1;
                c
            })
        });
        let h_cc = s.spawn(|| {
            let (strip, sry) = strip_opt?;
            let cc = pad_white(
                &extract_color_contrast_crop(strip, tess_scale, rel_x, *sry),
                pad,
            );
            let cc_pgm = encode_pgm(&cc);
            let tsv_cc = run_tesseract_lang(&cc_pgm, def_lang, "6", true)?;
            let boxes_cc = parse_tsv(&tsv_cc, tess_scale_i, pad as i32, def_min_conf);
            hit_test_candidate(&boxes_cc, rel_x, *sry, tess_tol, 24).map(|mut c| {
                c.pass_id = 3;
                c
            })
        });
        let h_full = s.spawn(|| {
            let tsv = run_tesseract_lang(&full_pgm, def_lang, "11", true)?;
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
    if candidates.is_empty() {
        std::thread::scope(|s| {
            let h_bin = s.spawn(|| {
                let (strip, sry) = strip_opt?;
                let bin = pad_white(&binarize_crop_adaptive(strip, tess_scale), pad);
                let bin_pgm = encode_pgm(&bin);
                let tsv_bin = run_tesseract_lang(&bin_pgm, def_lang, "6", true)?;
                let boxes_bin = parse_tsv(&tsv_bin, tess_scale_i, pad as i32, def_min_conf);
                hit_test_candidate(&boxes_bin, rel_x, *sry, tess_tol, 20).map(|mut c| {
                    c.pass_id = 4;
                    c
                })
            });
            let h_wm = s.spawn(|| {
                let (strip, sry) = strip_opt?;
                let wm2 = pad_white(&extract_white_text_mask(strip, tess_scale), pad);
                let wm2_pgm = encode_pgm(&wm2);
                let tsv_wm = run_tesseract_lang(&wm2_pgm, def_lang, "6", true)?;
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
    pub line_count: usize,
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
        sum_line_h: i32,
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
                let avg_h = (b.sum_line_h / (b.line_count.max(1) as i32)).max(12);
                let ref_h = avg_h.max(line.h).max(12);
                // Reject lines that significantly overlap vertically (same horizontal row / columns)
                // and lines separated by more than ~85% of line height (supports 1.5-1.75x web line-height).
                let y_close = gap_y >= -(ref_h / 3) && gap_y <= (ref_h * 85) / 100;
                if !y_close {
                    continue;
                }
                let x_overlap = line_right.min(b.right) - line.x.max(b.x);
                if x_overlap <= 0 {
                    continue;
                }
                let left_aligned = (line.x - b.x).abs() <= ((ref_h * 3) / 2).max(24);
                // Allow up to 1.55x height variance against the running average line height so
                // superscripts ([1], [note 1]) or inline icons don't fracture a body paragraph.
                let similar_h =
                    line.h * 100 <= avg_h * 155 && avg_h * 100 <= line.h * 155;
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
                // Require left-alignment OR substantial horizontal overlap (>= 55% of the narrower line)
                let min_w = line.w.min(b.right - b.x).max(1);
                let strong_overlap = x_overlap * 100 >= min_w * 55;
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
                    b.sum_line_h = b.sum_line_h.saturating_add(line.h);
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
                sum_line_h: line.h,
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
            line_count: b.line_count.max(1),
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
        if !crate::platform::screencast::ensure_screen_capture_permission() {
            return None;
        }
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
mod tests;
