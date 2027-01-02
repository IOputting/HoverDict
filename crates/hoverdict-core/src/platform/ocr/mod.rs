//! Local OCR: interactive area screenshot + dark-mode-aware hover word hit-test.

mod blocks;
mod hover;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
pub mod ppocr;
mod preprocess;
pub(crate) mod qr;
mod tesseract;
mod text_score;
pub(crate) mod toc;
#[cfg(target_os = "windows")]
mod windows;
mod word_hit;

use image::RgbImage;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;

pub use blocks::OcrBlock;
pub use hover::ocr_word_at_crop_cancellable;
pub use text_score::clean_ocr_text;
pub use word_hit::HoverOcrHints;

#[cfg(test)]
use blocks::group_lines_into_blocks;
use blocks::group_around_regions;
use ppocr::formula::Region;
#[cfg(test)]
use hover::{
    crop_hover_fingerprint, crop_hover_fingerprint_with_opts, hover_crop_cache_get,
    hover_crop_cache_put,
};
#[cfg(target_os = "macos")]
use macos::{
    prewarm_daemon, run_macos_ocr_cancellable, run_macos_ocr_lines_cancellable, shutdown_ocr,
};

pub fn shutdown_platform_ocr() {
    #[cfg(target_os = "macos")]
    shutdown_ocr();
}
#[cfg(test)]
use preprocess::{extract_color_contrast_crop, extract_white_text_mask, preprocess_crop_around};
use preprocess::{encode_pgm, estimate_median_line_height, pad_white, preprocess_crop_f32};
use tesseract::{parse_tsv_lines, run_tesseract_region_res};
#[cfg(test)]
use text_score::clean_cjk_punctuation_spaces;
use text_score::{looks_garbled_latin, score_ocr_text};
#[cfg(target_os = "windows")]
use windows::{
    run_windows_ocr_cancellable, run_windows_ocr_rgb_cancellable,
    run_windows_ocr_rgb_lines_cancellable, win_ocr, win_snip, WinOcrLinesOutcome,
};
#[cfg(test)]
use word_hit::{
    clean_word_token, find_mixed_latin_reocr_rect, find_mixed_latin_reocr_rects,
    has_consensus_early_return, hit_test, hit_test_below_icon, hit_test_candidate, is_strong_hit,
    merge_tight_fragments, select_best_candidate, HitCandidate, HitTier, OcrBox,
};
pub enum OcrBlocksOutcome {
    Blocks {
        full_text: String,
        blocks: Vec<OcrBlock>,
        img_w: u32,
        img_h: u32,
    },
    FilteredGraphicOnly,
    Empty,
}

/// Detect and trim outer uniform margins (e.g. large whitespace or solid-color canvas
/// padding around a smaller content area), returning `(offset_x, offset_y, cropped_rgb)`
/// when trimming shrinks the area by at least 20%. Preserves exact origin coordinates.
fn trim_uniform_margins(img: &RgbImage) -> Option<(u32, u32, RgbImage)> {
    let (w, h) = img.dimensions();
    if w < 64 || h < 64 {
        return None;
    }
    let raw = img.as_raw();
    let row_stride = (w as usize) * 3;
    // Reference background color from the four corners; only trim if at least 3 corners match.
    let corners = [
        (0usize, 0usize),
        (w as usize - 1, 0usize),
        (0usize, h as usize - 1),
        (w as usize - 1, h as usize - 1),
    ];
    let c_rgb: [[u8; 3]; 4] = corners.map(|(cx, cy)| {
        let idx = cy * row_stride + cx * 3;
        [raw[idx], raw[idx + 1], raw[idx + 2]]
    });
    let close = |a: [u8; 3], b: [u8; 3]| -> bool {
        (a[0] as i16 - b[0] as i16).abs() <= 10
            && (a[1] as i16 - b[1] as i16).abs() <= 10
            && (a[2] as i16 - b[2] as i16).abs() <= 10
    };
    let bg = c_rgb
        .iter()
        .copied()
        .find(|&cand| c_rgb.iter().filter(|&&other| close(cand, other)).count() >= 3)?;

    let mut min_x = w as usize;
    let mut min_y = h as usize;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for y in 0..(h as usize) {
        let row = &raw[y * row_stride..(y + 1) * row_stride];
        let mut row_has_fg = false;
        for x in 0..(w as usize) {
            let p = [row[x * 3], row[x * 3 + 1], row[x * 3 + 2]];
            if !close(p, bg) {
                row_has_fg = true;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
            }
        }
        if row_has_fg {
            if y < min_y {
                min_y = y;
            }
            max_y = y;
        }
    }
    if min_x > max_x || min_y > max_y {
        return None;
    }
    let pad = 16usize;
    let x0 = min_x.saturating_sub(pad) as u32;
    let y0 = min_y.saturating_sub(pad) as u32;
    let x1 = (max_x + 1 + pad).min(w as usize) as u32;
    let y1 = (max_y + 1 + pad).min(h as usize) as u32;
    let cw = x1.saturating_sub(x0);
    let ch = y1.saturating_sub(y0);
    if cw < 16 || ch < 16 {
        return None;
    }
    // Only allocate a trimmed subimage when it meaningfully reduces canvas size (>= 20%).
    if (cw as u64 * ch as u64) * 5 >= (w as u64 * h as u64) * 4 {
        return None;
    }
    let cropped = image::imageops::crop_imm(img, x0, y0, cw, ch).to_image();
    Some((x0, y0, cropped))
}

fn choose_tesseract_scale(cw: u32, ch: u32, median_line_h: Option<u32>) -> f32 {
    // Already-large headings (>= 36px tall) degrade and slow down if upscaled 2x-3x.
    if median_line_h.is_some_and(|h| h >= 36) {
        return 1.0;
    }
    let scale: f32 = if cw.min(ch) < 220 && cw.max(ch) < 1000 {
        3.0
    } else if cw.max(ch) <= 1200 {
        2.0
    } else {
        1.5
    };
    // Cap total scaled pixels (~9.2M px, e.g. 3840x2400) so huge multi-monitor canvases
    // stay fast and bounded in memory.
    let scaled_px = (cw as f64 * scale as f64) * (ch as f64 * scale as f64);
    if scaled_px > 9_500_000.0 {
        1.0
    } else {
        scale
    }
}

fn choose_tesseract_scale_for_image(img: &RgbImage) -> f32 {
    let (cw, ch) = img.dimensions();
    // Short-circuit before scanning pixels when the pixel budget already caps scale to 1.0.
    if choose_tesseract_scale(cw, ch, None) <= 1.0 {
        return 1.0;
    }
    choose_tesseract_scale(cw, ch, estimate_median_line_height(img))
}

/// Refine a single-line OCR block's bounding box against original RGB ink when the local
/// border background is uniform. Eliminates Tesseract's generous CJK vertical padding
/// (e.g. 26px box on a 13px glyph) while preserving punctuation, ascenders, and descenders,
/// and leaves boxes over complex/photo backgrounds untouched.
fn refine_line_box_to_ink(rgb: &RgbImage, b: &mut OcrBlock) {
    if b.line_count > 1 || b.w < 8 || b.h < 10 {
        return;
    }
    let (iw, ih) = rgb.dimensions();
    if iw == 0 || ih == 0 {
        return;
    }
    let x0 = b.x.clamp(0, iw as i32 - 1) as u32;
    let y0 = b.y.clamp(0, ih as i32 - 1) as u32;
    let x1 = (b.x + b.w).clamp(x0 as i32 + 1, iw as i32) as u32;
    let y1 = (b.y + b.h).clamp(y0 as i32 + 1, ih as i32) as u32;
    let bw = (x1 - x0) as usize;
    let bh = (y1 - y0) as usize;
    if bw < 6 || bh < 10 {
        return;
    }

    // Sample 1px border outside the box to estimate background color and uniformity.
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let bx0 = x0.saturating_sub(1);
    let by0 = y0.saturating_sub(1);
    let bx1 = (x1 + 1).min(iw);
    let by1 = (y1 + 1).min(ih);
    let step_x = (bw / 24).max(1) as u32;
    for x in (bx0..bx1).step_by(step_x as usize) {
        let p_top = rgb.get_pixel(x, by0).0;
        rs.push(p_top[0]);
        gs.push(p_top[1]);
        bs.push(p_top[2]);
        let p_bot = rgb.get_pixel(x, by1 - 1).0;
        rs.push(p_bot[0]);
        gs.push(p_bot[1]);
        bs.push(p_bot[2]);
    }
    for y in by0..by1 {
        let p_left = rgb.get_pixel(bx0, y).0;
        rs.push(p_left[0]);
        gs.push(p_left[1]);
        bs.push(p_left[2]);
        let p_right = rgb.get_pixel(bx1 - 1, y).0;
        rs.push(p_right[0]);
        gs.push(p_right[1]);
        bs.push(p_right[2]);
    }
    if rs.len() < 8 {
        return;
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let n = rs.len();
    let bg = [rs[n / 2], gs[n / 2], bs[n / 2]];
    // Check interquartile spread: if background is textured/photo/gradient, skip refinement.
    let iqr = (rs[n * 3 / 4] - rs[n / 4])
        .max(gs[n * 3 / 4] - gs[n / 4])
        .max(bs[n * 3 / 4] - bs[n / 4]);
    if iqr > 22 {
        return;
    }

    let is_ink = |p: [u8; 3]| -> bool {
        let dr = (p[0] as i16 - bg[0] as i16).abs();
        let dg = (p[1] as i16 - bg[1] as i16).abs();
        let db = (p[2] as i16 - bg[2] as i16).abs();
        dr.max(dg).max(db) >= 28
    };

    let mut ink_y0: Option<u32> = None;
    let mut ink_y1: u32 = y0;
    let mut ink_x0: u32 = x1;
    let mut ink_x1: u32 = x0;
    for y in y0..y1 {
        let mut row_ink = 0usize;
        let mut row_x0 = x1;
        let mut row_x1 = x0;
        for x in x0..x1 {
            if is_ink(rgb.get_pixel(x, y).0) {
                row_ink += 1;
                if x < row_x0 {
                    row_x0 = x;
                }
                if x + 1 > row_x1 {
                    row_x1 = x + 1;
                }
            }
        }
        if row_ink > 0 {
            if ink_y0.is_none() {
                ink_y0 = Some(y);
            }
            ink_y1 = y + 1;
            ink_x0 = ink_x0.min(row_x0);
            ink_x1 = ink_x1.max(row_x1);
        }
    }

    let Some(ny0) = ink_y0 else {
        return;
    };
    let nh = ink_y1.saturating_sub(ny0) as i32;
    let nw = ink_x1.saturating_sub(ink_x0) as i32;
    // Safety bounds: keep refined box only if it represents real glyph strokes (>= 6px tall
    // and at least 35% of the original height so we never collapse onto a stray dot).
    if nh >= 6 && nh * 100 >= b.h * 35 && nw >= 4 && nw * 100 >= b.w * 40 {
        b.x = ink_x0 as i32;
        b.y = ny0 as i32;
        b.w = nw;
        b.h = nh;
        b.avg_line_h = nh;
    }
}

fn ocr_rgb_tesseract_blocks(
    img: &RgbImage,
    regions: &[Region],
    leaders: &mut toc::LeaderCache,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<OcrBlocksOutcome, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    let (ow, oh) = img.dimensions();
    if ow == 0 || oh == 0 {
        return Ok(OcrBlocksOutcome::Empty);
    }
    let trimmed = trim_uniform_margins(img);
    let (off_x, off_y, work_img): (i32, i32, &RgbImage) = match trimmed {
        Some((ox, oy, ref sub)) => (ox as i32, oy as i32, sub),
        None => (0, 0, img),
    };
    let scale = choose_tesseract_scale_for_image(work_img);
    let gray = pad_white(&preprocess_crop_f32(work_img, scale), 12);
    let pgm = encode_pgm(&gray);
    drop(gray);
    // Prefer --psm 3 (automatic page segmentation) so multi-column layouts, tables, and
    // UI dialogs stay cleanly separated; fall back to --psm 6 if --psm 3 finds no lines.
    let mut lines = match run_tesseract_region_res(&pgm, "3", true, is_cancelled) {
        Ok(tsv) => parse_tsv_lines(&tsv, scale, 12),
        Err(tesseract::TesseractError::Cancelled) => {
            return Err("已取消".into());
        }
        Err(tesseract::TesseractError::NotInstalled) => {
            return Err(tesseract::TesseractError::NotInstalled.user_message());
        }
        Err(_) => Vec::new(),
    };
    if is_cancelled() {
        return Err("已取消".into());
    }
    if lines.is_empty() {
        let tsv = run_tesseract_region_res(&pgm, "6", true, is_cancelled)
            .map_err(|e| e.user_message())?;
        lines = parse_tsv_lines(&tsv, scale, 12);
    }
    if is_cancelled() {
        return Err("已取消".into());
    }
    if off_x != 0 || off_y != 0 {
        for l in &mut lines {
            l.x += off_x;
            l.y += off_y;
        }
    }
    // Group lines into blocks BEFORE ink refinement so raw Tesseract line heights and
    // baselines drive paragraph grouping; then refine single-line blocks to exact ink bounds.
    let lines = ppocr::native_fragments(img, lines, regions)?;
    let mut blocks = toc::group(img, lines, regions, leaders);
    for b in &mut blocks {
        refine_line_box_to_ink(img, b);
    }
    if blocks.is_empty() {
        return Ok(OcrBlocksOutcome::Empty);
    }
    let full_text = blocks
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(OcrBlocksOutcome::Blocks {
        full_text,
        blocks,
        img_w: ow.max(1),
        img_h: oh.max(1),
    })
}

fn ocr_rgb_tesseract_text(
    img: &RgbImage,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    let (ow, oh) = img.dimensions();
    if ow == 0 || oh == 0 {
        return Ok(String::new());
    }
    let trimmed = trim_uniform_margins(img);
    let work_img: &RgbImage = match trimmed {
        Some((_, _, ref sub)) => sub,
        None => img,
    };
    let scale = choose_tesseract_scale_for_image(work_img);
    let gray = pad_white(&preprocess_crop_f32(work_img, scale), 12);
    let pgm = encode_pgm(&gray);
    drop(gray);
    let raw = match run_tesseract_region_res(&pgm, "3", false, is_cancelled) {
        Ok(s) if !s.trim().is_empty() => s,
        Err(tesseract::TesseractError::Cancelled) => {
            return Err("已取消".into());
        }
        Err(tesseract::TesseractError::NotInstalled) => {
            return Err(tesseract::TesseractError::NotInstalled.user_message());
        }
        _ => {
            if is_cancelled() {
                return Err("已取消".into());
            }
            run_tesseract_region_res(&pgm, "6", false, is_cancelled)
                .map_err(|e| e.user_message())?
        }
    };
    Ok(clean_ocr_text(&raw))
}

/// Perform OCR directly on an in-memory `RgbImage` (zero PNG encode/decode overhead),
/// honoring the caller's per-scenario OCR routing (`system` or `ppocr_v6`, with automatic
/// fallback to system OCR if PP-OCRv6 is not installed or fails).
pub(crate) fn ocr_rgb_blocks_with_route_cancellable(
    rgb: &RgbImage,
    regions: &[Region],
    route: &crate::core::config::OcrRouteConfig,
    cpu_threads: u32,
    leaders: &mut toc::LeaderCache,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<OcrBlocksOutcome, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    if route.uses_ppocr() {
        let started = std::time::Instant::now();
        let (ow, oh) = rgb.dimensions();
        match ppocr::recognize_protected_lines_cancellable(
            rgb,
            &route.det_model,
            &route.rec_model,
            cpu_threads,
            regions,
            is_cancelled,
        ) {
            Ok(lines) => {
                if is_cancelled() {
                    return Err("已取消".into());
                }
                let raw_count = lines.len();
                let blocks = toc::group(rgb, lines, regions, leaders);
                crate::core::log::info(
                    "ocr",
                    &format!(
                        "overlay engine=ppocr_v6 raw_lines={raw_count} grouped_blocks={} elapsed_ms={}",
                        blocks.len(),
                        started.elapsed().as_millis()
                    ),
                );
                if blocks.is_empty() {
                    return Ok(OcrBlocksOutcome::Empty);
                }
                let full_text = blocks
                    .iter()
                    .map(|b| b.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(OcrBlocksOutcome::Blocks {
                    full_text,
                    blocks,
                    img_w: ow.max(1),
                    img_h: oh.max(1),
                });
            }
            Err(e) => {
                if is_cancelled() {
                    return Err("已取消".into());
                }
                crate::core::log::warn(
                    "ocr",
                    &format!("ppocr overlay fallback to system OCR: {e}"),
                );
            }
        }
    }
    system_blocks(rgb, regions, leaders, is_cancelled)
}

/// Perform OCR directly on an in-memory `RgbImage` (zero PNG encode/decode overhead).
#[cfg(test)]
pub(crate) fn ocr_rgb_blocks(rgb: &RgbImage) -> Result<OcrBlocksOutcome, String> {
    system_blocks(rgb, &[], &mut toc::LeaderCache::default(), &|| false)
}

fn system_blocks(
    rgb: &RgbImage,
    regions: &[Region],
    leaders: &mut toc::LeaderCache,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<OcrBlocksOutcome, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    #[cfg(target_os = "windows")]
    {
        let started = std::time::Instant::now();
        match run_windows_ocr_rgb_lines_cancellable(rgb, is_cancelled) {
            WinOcrLinesOutcome::Lines(lines, w, h) => {
                if is_cancelled() {
                    return Err("已取消".into());
                }
                let lines = ppocr::native_fragments(rgb, lines, regions)?;
                let raw_count = lines.len();
                let blocks = toc::group(rgb, lines, regions, leaders);
                crate::core::log::info(
                    "ocr",
                    &format!(
                        "overlay engine=windows_ocr raw_lines={raw_count} grouped_blocks={} elapsed_ms={}",
                        blocks.len(),
                        started.elapsed().as_millis()
                    ),
                );
                if !blocks.is_empty() {
                    let full_text = blocks
                        .iter()
                        .map(|b| b.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Ok(OcrBlocksOutcome::Blocks {
                        full_text,
                        blocks,
                        img_w: w,
                        img_h: h,
                    });
                }
            }
            WinOcrLinesOutcome::FilteredGraphicOnly => {
                return Ok(OcrBlocksOutcome::FilteredGraphicOnly);
            }
            WinOcrLinesOutcome::Empty => {
                if is_cancelled() {
                    return Err("已取消".into());
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    if let Ok(tmp) = crate::core::cache::create_owned_temp_path("hd_macblk", "png") {
        let started = std::time::Instant::now();
        let res = rgb
            .save(&tmp)
            .map_err(|e| e.to_string())
            .and_then(|_| run_macos_ocr_lines_cancellable(&tmp, is_cancelled));
        let _ = std::fs::remove_file(&tmp);
        if is_cancelled() {
            return Err("已取消".into());
        }
        match res {
            Err(e) => {
                crate::core::log::warn("ocr", &e);
                return ocr_rgb_tesseract_blocks(rgb, regions, leaders, is_cancelled)
                    .map_err(|other| format!("{e} / {other}"));
            }
            Ok((lines, w, h)) => {
                if lines.is_empty() {
                    return Ok(OcrBlocksOutcome::Empty);
                }
                let lines = ppocr::native_fragments(rgb, lines, regions)?;
                let raw_count = lines.len();
                let blocks = toc::group(rgb, lines, regions, leaders);
                crate::core::log::info(
                    "ocr",
                    &format!(
                        "overlay engine=macos_vision raw_lines={raw_count} grouped_blocks={} elapsed_ms={}",
                        blocks.len(),
                        started.elapsed().as_millis()
                    ),
                );
                if !blocks.is_empty() {
                    let full_text = blocks
                        .iter()
                        .map(|b| b.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Ok(OcrBlocksOutcome::Blocks {
                        full_text,
                        blocks,
                        img_w: w,
                        img_h: h,
                    });
                }
                return Ok(OcrBlocksOutcome::Empty);
            }
        }
    }

    ocr_rgb_tesseract_blocks(rgb, regions, leaders, is_cancelled)
}

pub fn ocr_rgb_text_with_route_cancellable(
    rgb: &RgbImage,
    route: &crate::core::config::OcrRouteConfig,
    cpu_threads: u32,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    if route.uses_ppocr() {
        match ppocr::recognize_text_cancellable(
            rgb,
            &route.det_model,
            &route.rec_model,
            cpu_threads,
            is_cancelled,
        ) {
            Ok(raw) => return Ok(clean_ocr_text(&raw)),
            Err(e) => {
                if is_cancelled() {
                    return Err("已取消".into());
                }
                crate::core::log::warn(
                    "ocr",
                    &format!("ppocr text fallback to system OCR: {e}"),
                );
            }
        }
    }
    ocr_rgb_text_cancellable(rgb, is_cancelled)
}

pub fn ocr_rgb_text(rgb: &RgbImage) -> Result<String, String> {
    ocr_rgb_text_cancellable(rgb, &|| false)
}

fn ocr_rgb_text_cancellable(
    rgb: &RgbImage,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(raw) = run_windows_ocr_rgb_cancellable(rgb, is_cancelled) {
            return Ok(clean_ocr_text(&raw));
        }
        if is_cancelled() {
            return Err("已取消".into());
        }
    }

    // Formula protection can turn a file capture into a masked RGB image.
    // Keep Vision available without ever handing it the unmasked source.
    #[cfg(target_os = "macos")]
    if let Ok(tmp) = crate::core::cache::create_owned_temp_path("hd_mactext", "png") {
        let result = rgb
            .save(&tmp)
            .map_err(|e| e.to_string())
            .and_then(|_| run_macos_ocr_cancellable(&tmp, is_cancelled));
        let _ = std::fs::remove_file(tmp);
        if is_cancelled() {
            return Err("已取消".into());
        }
        return result.map(|raw| clean_ocr_text(&raw)).or_else(|e| {
            ocr_rgb_tesseract_text(rgb, is_cancelled).map_err(|other| format!("{e} / {other}"))
        });
    }
    ocr_rgb_tesseract_text(rgb, is_cancelled)
}

pub fn ocr_image_file_with_route_cancellable(
    path: &PathBuf,
    route: &crate::core::config::OcrRouteConfig,
    cpu_threads: u32,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    if route.uses_ppocr() {
        if let Ok(img) = image::open(path) {
            let rgb = img.to_rgb8();
            match ppocr::recognize_text_cancellable(
                &rgb,
                &route.det_model,
                &route.rec_model,
                cpu_threads,
                is_cancelled,
            ) {
                Ok(raw) => return Ok(clean_ocr_text(&raw)),
                Err(e) => {
                    if is_cancelled() {
                        return Err("已取消".into());
                    }
                    crate::core::log::warn(
                        "ocr",
                        &format!("ppocr file fallback to system OCR: {e}"),
                    );
                }
            }
        }
    }
    ocr_image_file_cancellable(path, is_cancelled)
}

fn ocr_image_file_cancellable(
    path: &PathBuf,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(raw) = run_windows_ocr_cancellable(path, is_cancelled) {
            return Ok(clean_ocr_text(&raw));
        }
        if is_cancelled() {
            return Err("已取消".into());
        }
    }

    let fallback = || {
        if is_cancelled() {
            return Err("已取消".into());
        }
        let img = image::open(path).map_err(|e| e.to_string())?.to_rgb8();
        ocr_rgb_tesseract_text(&img, is_cancelled)
    };
    #[cfg(target_os = "macos")]
    {
        let res = run_macos_ocr_cancellable(path, is_cancelled);
        if is_cancelled() {
            return Err("已取消".into());
        }
        res.map(|raw| clean_ocr_text(&raw))
            .or_else(|e| fallback().map_err(|other| format!("{e} / {other}")))
    }
    #[cfg(not(target_os = "macos"))]
    fallback()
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
        prewarm_daemon();
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturedFileOwnership {
    /// Created by HoverDict inside our private temp dir; safe to delete when finished.
    OwnedTemp,
    /// Returned by an external provider (e.g. XDG Desktop Portal) or borrowed; never delete.
    External,
}

pub struct CapturedArea {
    pub path: Option<PathBuf>,
    pub file_ownership: CapturedFileOwnership,
    pub rgb: Option<RgbImage>,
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
        let result = tokio::task::spawn_blocking(|| -> Result<Option<CapturedArea>, String> {
            let rect = match macos::select_rect() {
                Ok(None) => return Ok(None),
                Ok(Some(r)) => Some(r),
                Err(e) if e.contains("超时") => return Err(e),
                Err(e) => {
                    crate::core::log::warn("ocr", &e);
                    crate::platform::send_notification("HoverDict OCR", "框选助手不可用，改用系统截图，无法原位覆盖");
                    None
                }
            };
            let out = crate::core::cache::create_owned_temp_path("hd_ocr", "png")
                .map_err(|e| format!("无法创建截图临时文件：{e}"))?;
            let mut cmd = Command::new("/usr/sbin/screencapture");
            cmd.args(["-x", "-t", "png"]);
            if let Some([x, y, w, h]) = rect {
                std::thread::sleep(std::time::Duration::from_millis(90));
                cmd.arg(format!("-R{x},{y},{w},{h}"));
            } else {
                cmd.arg("-i");
            }
            let timeout = if rect.is_some() { 8 } else { 120 };
            let capture = crate::platform::screencast::run_capture(cmd.arg(&out), timeout);
            if matches!(capture, Ok(true)) && image::image_dimensions(&out).is_ok() {
                return Ok(Some(CapturedArea {
                    path: Some(out),
                    file_ownership: CapturedFileOwnership::OwnedTemp,
                    rgb: None,
                    rect,
                    rect_is_logical: true,
                }));
            }
            let _ = std::fs::remove_file(out);
            match capture {
                Err(e) => Err(e),
                Ok(false) if rect.is_none() => Ok(None), // System picker cancelled.
                Ok(false) => Err("系统截图失败，请检查屏幕录制权限".into()),
                Ok(true) => Err("无法读取截图，请重新框选".into()),
            }
        }).await.unwrap_or_else(|e| Err(format!("截图任务异常：{e}")));
        result.unwrap_or_else(|e| {
            crate::core::log::warn("ocr", &e);
            crate::platform::send_notification("HoverDict OCR", &e);
            None
        })
    }

    #[cfg(target_os = "windows")]
    {
        tokio::task::spawn_blocking(win_snip::capture_area)
            .await
            .ok()
            .flatten()
            .map(|(rgb, rect)| CapturedArea {
                path: None,
                file_ownership: CapturedFileOwnership::External,
                rgb: Some(rgb),
                rect: Some(rect),
                rect_is_logical: false,
            })
    }
}

#[cfg(test)]
mod tests;
