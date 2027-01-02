//! Hover-word OCR pipeline: spatial crop fingerprint cache, DPI-scaled tuning,
//! and per-backend pass orchestration.

#[cfg(target_os = "macos")]
mod macos_passes;
mod tesseract_passes;
#[cfg(target_os = "windows")]
mod windows_passes;

use image::{imageops, RgbImage};
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use macos_passes::run_macos_hover_passes;
use tesseract_passes::run_tesseract_hover_passes;
#[cfg(target_os = "windows")]
use windows_passes::run_windows_hover_passes;

use super::looks_garbled_latin;
use super::tesseract::tesseract_available;
use super::word_hit::{
    has_consensus_early_return, hit_test_candidate, is_strong_hit, select_best_candidate,
    HitCandidate, HitTier, HoverOcrHints,
};
const HOVER_CROP_CACHE_CAP: usize = 16;
const HOVER_CROP_CACHE_TTL: Duration = Duration::from_secs(15);

type HoverCropCacheEntry = (u64, Instant, Option<String>);

static HOVER_CROP_CACHE: LazyLock<Mutex<VecDeque<HoverCropCacheEntry>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(HOVER_CROP_CACHE_CAP)));

/// Fast FNV-1a spatial fingerprint around `(rel_x, rel_y)` so repeated hovers on the exact
/// same static region hit memory in <1ms without spawning OCR subprocesses.
/// Scales window & stride by DPI and extends downward on desktop icons to cover icon labels.
pub(super) fn crop_hover_fingerprint_with_opts(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    dpi_scale: f32,
    is_desktop: bool,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x100000001b3);
    };
    let eff_dpi = if dpi_scale > 0.5 {
        dpi_scale.clamp(1.0, 3.0)
    } else if crop.width() >= 640 {
        2.0
    } else {
        1.0
    };
    let qx = (rel_x / 3) * 3;
    let qy = (rel_y / 3) * 3;
    mix(crop.width() as u64);
    mix(crop.height() as u64);
    mix(qx as u64);
    mix(qy as u64);
    mix((eff_dpi * 10.0).round() as u64);
    mix(u64::from(is_desktop));

    let half_x = (160.0 * eff_dpi).round() as i32;
    let half_y_up = (28.0 * eff_dpi).round() as i32;
    let half_y_down = if is_desktop {
        (76.0 * eff_dpi).round() as i32
    } else {
        (28.0 * eff_dpi).round() as i32
    };
    let x0 = (qx - half_x).max(0) as u32;
    let x1 = (qx + half_x).clamp(0, crop.width() as i32) as u32;
    let y0 = (qy - half_y_up).max(0) as u32;
    let y1 = (qy + half_y_down).clamp(0, crop.height() as i32) as u32;
    let step_x = (4.0 * eff_dpi).round().max(4.0) as u32;
    let step_y = (2.0 * eff_dpi).round().max(2.0) as u32;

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

#[cfg(test)]
pub(super) fn crop_hover_fingerprint(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    dpi_scale: f32,
) -> u64 {
    crop_hover_fingerprint_with_opts(crop, rel_x, rel_y, dpi_scale, false)
}

pub(super) fn hover_crop_cache_get(fp: u64) -> Option<Option<String>> {
    let mut cache = HOVER_CROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    cache.retain(|(_, ts, _)| now.duration_since(*ts) < HOVER_CROP_CACHE_TTL);
    cache
        .iter()
        .rev()
        .find(|(k, _, _)| *k == fp)
        .map(|(_, _, val)| val.clone())
}

pub(super) fn hover_crop_cache_put(fp: u64, val: Option<String>) {
    let mut cache = HOVER_CROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|(k, _, _)| *k != fp);
    if cache.len() >= HOVER_CROP_CACHE_CAP {
        cache.pop_front();
    }
    cache.push_back((fp, Instant::now(), val));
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
        let mut fp = crop_hover_fingerprint_with_opts(
            crop,
            rel_x,
            rel_y,
            hints.dpi_scale,
            hints.is_desktop,
        );
        fp ^= u64::from(hints.ocr_route.uses_ppocr());
        fp = fp.wrapping_mul(0x100000001b3);
        if hints.ocr_route.uses_ppocr() {
            for b in hints
                .ocr_route
                .det_model
                .bytes()
                .chain(std::iter::once(b':'))
                .chain(hints.ocr_route.rec_model.bytes())
            {
                fp ^= u64::from(b);
                fp = fp.wrapping_mul(0x100000001b3);
            }
        }
        if let Some(hit) = hover_crop_cache_get(fp) {
            return hit;
        }
        Some(fp)
    } else {
        None
    };

    let result = ocr_word_at_crop_inner(crop, rel_x, rel_y, hints, &is_cancelled);
    if let Some(fp) = cache_fp {
        // Cache only confirmed non-empty hits so transient OCR misses/timeouts never poison
        // retries for 15 seconds.
        if result.is_some() && !is_cancelled() {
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

    if hints.ocr_route.uses_ppocr() {
        if is_cancelled() {
            return None;
        }
        match super::ppocr::recognize_hover_boxes(
            crop,
            &hints.ocr_route.det_model,
            &hints.ocr_route.rec_model,
            hints.ocr_cpu_threads,
            is_cancelled,
        ) {
            Ok(pp) => {
                if is_cancelled() {
                    return None;
                }
                if let Some(mut cand) =
                    hit_test_candidate(&pp.boxes, rel_x, rel_y, tuning.full_hit_tol, 24)
                {
                    let tol = tuning.full_hit_tol;
                    let hit_conf = pp
                        .line_confs
                        .iter()
                        .filter(|&&(lx, ly, lw, lh, _)| {
                            rel_x >= lx - tol
                                && rel_x <= lx + lw + tol
                                && rel_y >= ly - tol
                                && rel_y <= ly + lh + tol
                        })
                        .map(|&(_, _, _, _, conf)| conf)
                        .fold(0.0f32, f32::max);
                    cand.pass_id = 20;
                    if cand.tier == HitTier::Inside
                        && is_strong_hit(&cand.word)
                        && !looks_garbled_latin(&cand.word)
                        && hit_conf >= 0.70
                    {
                        candidates.push(cand);
                        return select_best_candidate(&candidates, hints);
                    }
                    // Weak, boundary (`Near`/`SameLine`), garbled, or low-confidence PP-OCR hits
                    // stay in the candidate pool and let system OCR verify & vote alongside them.
                    cand.weight = if hit_conf < 0.70 { 14 } else { 20 };
                    candidates.push(cand);
                }
            }
            Err(e) => {
                if is_cancelled() {
                    return None;
                }
                crate::core::log::warn("ocr", &format!("ppocr hover fallback to system OCR: {e}"));
            }
        }
    }
    if is_cancelled() {
        return None;
    }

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
        is_cancelled,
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
