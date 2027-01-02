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

    let raw_result = ocr_word_at_crop_inner(crop, rel_x, rel_y, hints, &is_cancelled);
    let result = raw_result.and_then(|(word, word_x_range)| {
        let eff_dpi = if hints.dpi_scale > 0.5 {
            hints.dpi_scale.clamp(1.0, 3.0)
        } else if crop.width() >= 640 {
            2.0
        } else {
            1.0
        };
        refine_trailing_cjk_period_misread(crop, rel_x, rel_y, eff_dpi, word, word_x_range)
    });
    if let Some(fp) = cache_fp {
        // Cache only confirmed non-empty hits so transient OCR misses/timeouts never poison
        // retries for 15 seconds.
        if result.is_some() && !is_cancelled() {
            hover_crop_cache_put(fp, result.clone());
        }
    }
    result
}

/// Inspect the crop ink around an OCR-winning ASCII word ending in `'o'`/`'O'`/`'0'` (e.g.
/// `"hovero"` from `"hover。"`). Uses the column-group shape test (preceding median height `H`,
/// tail group `w <= 0.75*H`, `h <= 0.70*H`, aspect `0.6..=1.5`, vertical center drop `>= 0.25*H`)
/// on both light and dark backgrounds:
/// - If the cursor is directly over the trailing `。` glyph, returns `None`.
/// - If the cursor is on the word body and the tail is a lowered small circle, trims `'o'`/`'O'`/`'0'`.
/// - Otherwise preserves the original word untouched (protecting real `hello`, `video`, `win10`, etc.).
pub(super) fn refine_trailing_cjk_period_misread(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    dpi_scale: f32,
    word: String,
    word_x_range: Option<(i32, i32)>,
) -> Option<String> {
    if word.len() < 4 || !word.is_ascii() || crate::core::text::is_known_tech_token(&word) {
        return Some(word);
    }
    let last = *word.as_bytes().last()?;
    if !matches!(last, b'o' | b'O' | b'0') {
        return Some(word);
    }
    let stem = &word[..word.len() - 1];
    if stem.bytes().filter(|b| b.is_ascii_alphabetic()).count() < 3 {
        return Some(word);
    }
    let (iw, ih) = (crop.width() as i32, crop.height() as i32);
    if iw < 8 || ih < 8 {
        return Some(word);
    }
    let half_h = (22.0 * dpi_scale.clamp(1.0, 3.0)).round() as i32;
    let pad_x = (6.0 * dpi_scale.clamp(1.0, 3.0)).round() as i32;
    let (sx0, sx1) = match word_x_range {
        Some((x0, x1)) if x1 > x0 => ((x0 - pad_x).clamp(0, iw - 1), (x1 + pad_x).clamp(1, iw)),
        _ => {
            let est_half = (60.0 * dpi_scale.clamp(1.0, 3.0)).round() as i32;
            ((rel_x - est_half).clamp(0, iw - 1), (rel_x + est_half).clamp(1, iw))
        }
    };
    let sy0 = (rel_y - half_h).clamp(0, ih - 1);
    let sy1 = (rel_y + half_h).clamp(sy0 + 1, ih);
    if sx1 - sx0 < 8 || sy1 - sy0 < 6 {
        return Some(word);
    }

    // Estimate local background RGB from the top & bottom rows of the search band (light & dark safe).
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    for x in (sx0..sx1).step_by(((sx1 - sx0) as usize / 24).max(1)) {
        for &y in &[sy0, sy1 - 1] {
            let p = crop.get_pixel(x as u32, y as u32).0;
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
    }
    if rs.len() < 6 {
        return Some(word);
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let n = rs.len();
    let bg = [rs[n / 2], gs[n / 2], bs[n / 2]];
    let iqr = (rs[n * 3 / 4] - rs[n / 4])
        .max(gs[n * 3 / 4] - gs[n / 4])
        .max(bs[n * 3 / 4] - bs[n / 4]);
    if iqr > 32 {
        return Some(word);
    }

    let is_ink = |x: i32, y: i32| -> bool {
        let p = crop.get_pixel(x as u32, y as u32).0;
        let dr = (p[0] as i16 - bg[0] as i16).abs();
        let dg = (p[1] as i16 - bg[1] as i16).abs();
        let db = (p[2] as i16 - bg[2] as i16).abs();
        dr.max(dg).max(db) >= 32
    };

    // Isolate the single text line around `rel_y` by expanding outward from inked rows near `rel_y`
    // and stopping at 2 consecutive blank rows so neighboring lines never pollute vertical bounds.
    let band_h = (sy1 - sy0) as usize;
    let mut row_ink = vec![false; band_h];
    for y in sy0..sy1 {
        let ry = (y - sy0) as usize;
        for x in sx0..sx1 {
            if is_ink(x, y) {
                row_ink[ry] = true;
                break;
            }
        }
    }
    let anchor_ry = (rel_y.clamp(sy0, sy1 - 1) - sy0) as usize;
    let seed_rad = (6.0 * dpi_scale.clamp(1.0, 3.0)).round() as usize;
    let seed_lo = anchor_ry.saturating_sub(seed_rad);
    let seed_hi = (anchor_ry + seed_rad + 1).min(band_h);
    let mut ly0 = None;
    let mut ly1 = 0usize;
    for (ry, &has) in row_ink.iter().enumerate().take(seed_hi).skip(seed_lo) {
        if has {
            if ly0.is_none() {
                ly0 = Some(ry);
            }
            ly1 = ry + 1;
        }
    }
    let Some(mut line_ry0) = ly0 else {
        return Some(word);
    };
    let mut line_ry1 = ly1;
    let mut blank = 0usize;
    let mut r = line_ry0;
    while r > 0 {
        r -= 1;
        if row_ink[r] {
            line_ry0 = r;
            blank = 0;
        } else {
            blank += 1;
            if blank > 2 {
                break;
            }
        }
    }
    blank = 0;
    r = line_ry1;
    while r < band_h {
        if row_ink[r] {
            line_ry1 = r + 1;
            blank = 0;
        } else {
            blank += 1;
            if blank > 2 {
                break;
            }
        }
        r += 1;
    }
    let line_y0 = sy0 + line_ry0 as i32;
    let line_y1 = sy0 + line_ry1 as i32;

    // Group contiguous inked columns within `[sx0..sx1, line_y0..line_y1]`.
    #[derive(Clone, Copy)]
    struct ColGroup {
        x0: i32,
        x1: i32,
        y0: i32,
        y1: i32,
    }
    let mut groups: Vec<ColGroup> = Vec::new();
    let mut cur: Option<ColGroup> = None;
    for x in sx0..sx1 {
        let mut c_y0: Option<i32> = None;
        let mut c_y1 = 0i32;
        for y in line_y0..line_y1 {
            if is_ink(x, y) {
                if c_y0.is_none() {
                    c_y0 = Some(y);
                }
                c_y1 = y;
            }
        }
        if let Some(gy0) = c_y0 {
            if let Some(ref mut g) = cur {
                g.x1 = x;
                g.y0 = g.y0.min(gy0);
                g.y1 = g.y1.max(c_y1);
            } else {
                cur = Some(ColGroup {
                    x0: x,
                    x1: x,
                    y0: gy0,
                    y1: c_y1,
                });
            }
        } else if let Some(g) = cur.take() {
            groups.push(g);
        }
    }
    if let Some(g) = cur.take() {
        groups.push(g);
    }
    if groups.len() < 4 {
        return Some(word);
    }

    let tail = *groups.last()?;
    let prev_end = groups.len() - 1;
    let prev_start = prev_end.saturating_sub(5);
    let prev = &groups[prev_start..prev_end];
    if prev.len() < 3 {
        return Some(word);
    }

    let mut heights: Vec<f32> = prev.iter().map(|g| (g.y1 - g.y0 + 1) as f32).collect();
    let mut centers: Vec<f32> = prev.iter().map(|g| (g.y0 + g.y1) as f32 * 0.5).collect();
    heights.sort_by(|a, b| a.total_cmp(b));
    centers.sort_by(|a, b| a.total_cmp(b));
    let median_f32 = |v: &[f32]| -> f32 {
        let m = v.len() / 2;
        if v.len() % 2 == 1 {
            v[m]
        } else {
            (v[m - 1] + v[m]) * 0.5
        }
    };
    let med_h = median_f32(&heights);
    let med_cy = median_f32(&centers);
    if med_h < 5.0 {
        return Some(word);
    }

    let tail_w = (tail.x1 - tail.x0 + 1) as f32;
    let tail_h = (tail.y1 - tail.y0 + 1) as f32;
    let tail_cy = (tail.y0 + tail.y1) as f32 * 0.5;
    let aspect = tail_w / tail_h.max(1.0);

    let looks_like_cjk_period = tail_w >= 2.0
        && tail_h >= 2.0
        && tail_w <= med_h * 0.75
        && tail_h <= med_h * 0.70
        && (0.60..=1.50).contains(&aspect)
        && (tail_cy - med_cy) >= med_h * 0.25;

    if looks_like_cjk_period {
        if rel_x >= tail.x0 - 1 && rel_x <= tail.x1 + 2 {
            return None;
        }
        return Some(stem.to_string());
    }
    Some(word)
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

fn winning_x_range(candidates: &[HitCandidate], winner: &str) -> Option<(i32, i32)> {
    let mut best: Option<(i32, i32)> = None;
    for c in candidates {
        if c.word.eq_ignore_ascii_case(winner) {
            if let Some((x0, x1)) = c.x_range {
                best = Some(match best {
                    Some((a0, a1)) => (a0.min(x0), a1.max(x1)),
                    None => (x0, x1),
                });
            }
        }
    }
    best
}

fn ocr_word_at_crop_inner(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    hints: &HoverOcrHints,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<(String, Option<(i32, i32)>)> {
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
                        let xr = cand.x_range;
                        candidates.push(cand);
                        return select_best_candidate(&candidates, hints)
                            .map(|w| (w, xr));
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
        let xr = winning_x_range(&candidates, &early);
        return Some((early, xr));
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
        let xr = winning_x_range(&candidates, &early);
        return Some((early, xr));
    }

    if is_cancelled() {
        return None;
    }
    if let Some(early) = has_consensus_early_return(&candidates) {
        let w = select_best_candidate(&candidates, hints).unwrap_or(early);
        let xr = winning_x_range(&candidates, &w);
        return Some((w, xr));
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
            let xr = winning_x_range(&candidates, &early);
            return Some((early, xr));
        }
    }

    select_best_candidate(&candidates, hints).map(|w| {
        let xr = winning_x_range(&candidates, &w);
        (w, xr)
    })
}
