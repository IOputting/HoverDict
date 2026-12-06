//! Local OCR: interactive area screenshot + dark-mode-aware hover word hit-test.

#[cfg(target_os = "macos")]
mod macos;
mod preprocess;
#[cfg(target_os = "windows")]
mod windows;
mod word_hit;

#[cfg(target_os = "linux")]
use futures_util::StreamExt;
use image::{imageops, RgbImage};
use regex::Regex;
#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

#[cfg(target_os = "linux")]
use super::{desktop_env, is_wayland, which};

pub use word_hit::HoverOcrHints;

#[cfg(target_os = "macos")]
use macos::{get_macos_ocr_helper, run_macos_ocr, run_macos_ocr_boxes};
#[cfg(target_os = "macos")]
use preprocess::encode_rgb_png_scaled;
use preprocess::{
    binarize_crop_adaptive, encode_png, extract_white_text_mask, pad_white, preprocess_crop,
    preprocess_crop_around,
};
#[cfg(target_os = "windows")]
use windows::{run_windows_ocr, run_windows_ocr_boxes_gray, run_windows_ocr_boxes_rgb, win_ocr, win_snip};
#[cfg(any(target_os = "windows", test))]
use word_hit::{hit_test_below_icon, is_strong_hit};
#[cfg(test)]
use word_hit::{hit_test, merge_tight_fragments};
use word_hit::{
    clean_word_token, has_consensus_early_return, hit_test_candidate, is_cjk,
    select_best_candidate, HitCandidate, OcrBox,
};
fn tesseract_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let mut cmd = Command::new("tesseract");
        cmd.arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.status().map(|s| s.success()).unwrap_or(false)
    })
}

fn tesseract_default_lang() -> &'static str {
    static LANG: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    *LANG.get_or_init(|| {
        let mut cmd = Command::new("tesseract");
        cmd.arg("--list-langs")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        if let Ok(out) = cmd.output() {
            let txt = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let has_chi = txt.lines().any(|l| l.trim() == "chi_sim");
            let has_eng = txt.lines().any(|l| l.trim() == "eng");
            if has_chi && has_eng {
                return "chi_sim+eng";
            } else if has_chi {
                return "chi_sim";
            }
        }
        "eng"
    })
}

fn run_tesseract_lang(png_bytes: &[u8], lang: &str, psm: &str, tsv: bool) -> Option<String> {
    if !tesseract_available() {
        return None;
    }
    let mut args = vec!["stdin", "stdout", "-l", lang, "--psm", psm, "--dpi", "300"];
    if tsv {
        args.push("tsv");
    }
    let mut cmd = Command::new("tesseract");
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(png_bytes);
    }
    let out = child.wait_with_output().ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        None
    }
}

fn run_tesseract(png_bytes: &[u8], psm: &str, tsv: bool) -> Option<String> {
    run_tesseract_lang(png_bytes, tesseract_default_lang(), psm, tsv)
}

fn parse_tsv(tsv: &str, scale: i32, pad: i32, min_conf: f32) -> Vec<OcrBox> {
    let mut boxes = Vec::new();
    for line in tsv.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 12 {
            continue;
        }
        let conf: f32 = cols[10].parse().unwrap_or(-1.0);
        if conf < min_conf {
            continue;
        }
        let text = clean_word_token(cols[11]);
        if text.is_empty() {
            continue;
        }
        let left: i32 = (cols[6].parse::<i32>().unwrap_or(0) - pad).max(0);
        let top: i32 = (cols[7].parse::<i32>().unwrap_or(0) - pad).max(0);
        let width: i32 = cols[8].parse().unwrap_or(0);
        let height: i32 = cols[9].parse().unwrap_or(0);
        if width <= 0 || height <= 0 {
            continue;
        }
        let rw = (width / scale).max(1);
        let rh = (height / scale).max(1);
        if rh > 140 {
            continue;
        }
        boxes.push(OcrBox {
            text: text.to_string(),
            x: left / scale,
            y: top / scale,
            w: rw,
            h: rh,
        });
    }
    boxes
}


pub fn ocr_word_at_crop_with_hints(
    crop: &RgbImage,
    rel_x: i32,
    rel_y: i32,
    hints: &HoverOcrHints,
) -> Option<String> {
    if crop.width() == 0 || crop.height() == 0 {
        return None;
    }

    let mut candidates: Vec<HitCandidate> = Vec::new();

    // Scale vertical strip & hit-test tolerances for Retina / 2x HiDPI crops
    let dpi_mult: i32 = if crop.width() >= 640 { 2 } else { 1 };
    let strip_half_h = 22 * dpi_mult;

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
                            weight: i32|
         -> Vec<HitCandidate> {
            sets.into_iter()
                .filter_map(|b| hit_test_candidate(&b, rx, ry, tol, weight))
                .collect()
        };

        if hints.is_desktop {
            // Desktop wallpaper / icon labels: prioritize white-text mask (3x & 2x) in parallel
            std::thread::scope(|s| {
                let h_full = s.spawn(|| {
                    collect_hits(run_windows_ocr_boxes_rgb(crop, 2), rel_x, rel_y, 8, 10)
                });
                let h_wm3 = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => {
                        let wm = extract_white_text_mask(strip, 3);
                        collect_hits(run_windows_ocr_boxes_gray(&wm, 3), rel_x, *sry, 10, 28)
                    }
                    None => Vec::new(),
                });
                let h_wm2 = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => {
                        let wm = extract_white_text_mask(strip, 2);
                        collect_hits(run_windows_ocr_boxes_gray(&wm, 2), rel_x, *sry, 10, 24)
                    }
                    None => Vec::new(),
                });
                let h_bin = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => {
                        let bin = binarize_crop_adaptive(strip, 2);
                        collect_hits(run_windows_ocr_boxes_gray(&bin, 2), rel_x, *sry, 10, 14)
                    }
                    None => Vec::new(),
                });

                for h in [h_wm3, h_wm2, h_bin, h_full] {
                    if let Ok(mut list) = h.join() {
                        candidates.append(&mut list);
                    }
                }
            });
        } else {
            // Normal UI: Phase 1 runs full RGB 2x + strip RGB 2x in parallel across installed languages.
            // Return immediately only when >= 2 passes agree on a clean word.
            std::thread::scope(|s| {
                let h_full = s.spawn(|| {
                    collect_hits(run_windows_ocr_boxes_rgb(crop, 2), rel_x, rel_y, 8, 18)
                });
                let h_strip = s.spawn(|| match strip_opt.as_ref() {
                    Some((strip, sry)) => {
                        collect_hits(run_windows_ocr_boxes_rgb(strip, 2), rel_x, *sry, 10, 18)
                    }
                    None => Vec::new(),
                });

                for h in [h_full, h_strip] {
                    if let Ok(mut list) = h.join() {
                        candidates.append(&mut list);
                    }
                }
            });

            if let Some(early) = has_consensus_early_return(&candidates) {
                return select_best_candidate(&candidates, hints).or(Some(early));
            }

            // Phase 2: Low-contrast / wallpaper / dark-mode fallback passes in parallel
            if let Some((ref strip, sry)) = strip_opt {
                std::thread::scope(|s| {
                    let h_wm3 = s.spawn(|| {
                        let wm = extract_white_text_mask(strip, 3);
                        collect_hits(run_windows_ocr_boxes_gray(&wm, 3), rel_x, sry, 10, 22)
                    });
                    let h_wm2 = s.spawn(|| {
                        let wm = extract_white_text_mask(strip, 2);
                        collect_hits(run_windows_ocr_boxes_gray(&wm, 2), rel_x, sry, 10, 20)
                    });
                    let h_bin = s.spawn(|| {
                        let bin = binarize_crop_adaptive(strip, 2);
                        collect_hits(run_windows_ocr_boxes_gray(&bin, 2), rel_x, sry, 10, 14)
                    });

                    for h in [h_wm3, h_wm2, h_bin] {
                        if let Ok(mut list) = h.join() {
                            candidates.append(&mut list);
                        }
                    }
                });
            }
        }

        // If cursor is likely resting on an icon graphic (no direct hit yet), scan further below rel_y
        let has_direct_strong = candidates.iter().any(|c| c.direct && is_strong_hit(&c.word));
        if !has_direct_strong && (hints.is_desktop || candidates.is_empty()) {
            let by1 = ((rel_y + 8).max(0) as u32).min(crop.height());
            let by2 = ((rel_y + 74).max(0) as u32).min(crop.height());
            if by2 > by1 + 14 {
                let lower = imageops::crop_imm(crop, 0, by1, crop.width(), by2 - by1).to_image();
                std::thread::scope(|s| {
                    let h_lwm = s.spawn(|| {
                        let wm = extract_white_text_mask(&lower, 2);
                        run_windows_ocr_boxes_gray(&wm, 2)
                            .into_iter()
                            .filter_map(|b| hit_test_below_icon(&b, rel_x, 16))
                            .collect::<Vec<_>>()
                    });
                    let h_lrgb = s.spawn(|| {
                        run_windows_ocr_boxes_rgb(&lower, 2)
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
            });
            let h_strip = s.spawn(|| {
                let (strip, sry) = strip_opt.as_ref()?;
                let (rgb_png2, rw2, rh2) = encode_rgb_png_scaled(strip, mac_scale);
                run_macos_ocr_boxes(&rgb_png2, rw2, rh2, mac_scale_i)
                    .and_then(|b| hit_test_candidate(&b, rel_x, *sry, strip_tol, 18))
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
                let h_wm = s.spawn(|| {
                    let white_mask = extract_white_text_mask(strip, mac_scale);
                    let wm_png = encode_png(&white_mask);
                    run_macos_ocr_boxes(&wm_png, white_mask.width(), white_mask.height(), mac_scale_i)
                        .and_then(|b| hit_test_candidate(&b, rel_x, sry, strip_tol, 20))
                });
                let h_bin = s.spawn(|| {
                    let bin_strip = binarize_crop_adaptive(strip, mac_scale);
                    let bin_png = encode_png(&bin_strip);
                    run_macos_ocr_boxes(&bin_png, bin_strip.width(), bin_strip.height(), mac_scale_i)
                        .and_then(|b| hit_test_candidate(&b, rel_x, sry, strip_tol, 14))
                });
                for h in [h_wm, h_bin] {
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

        // Phase 1: fast tight single-line (--psm 7) + medium strip (--psm 6) in parallel.
        // Pure-`eng` passes require higher confidence (>= 45) so they never hallucinate
        // low-confidence ASCII words over Chinese text; `chi_sim+eng` gets priority weight.
        std::thread::scope(|s| {
            let h_tight_eng = s.spawn(|| {
                let (sub, rx, ry) = tight_opt.as_ref()?;
                let proc_img = pad_white(&preprocess_crop_around(sub, tess_scale, *rx, *ry), PAD);
                let png = encode_png(&proc_img);
                let tsv = run_tesseract_lang(&png, "eng", "7", true)?;
                let boxes = parse_tsv(&tsv, tess_scale_i, PAD as i32, 45.0);
                hit_test_candidate(&boxes, *rx, *ry, tess_tol, 20)
            });
            let h_tight_def = s.spawn(|| {
                if def_lang == "eng" {
                    return None;
                }
                let (sub, rx, ry) = tight_opt.as_ref()?;
                let proc_img = pad_white(&preprocess_crop_around(sub, tess_scale, *rx, *ry), PAD);
                let png = encode_png(&proc_img);
                let tsv = run_tesseract_lang(&png, def_lang, "7", true)?;
                let boxes = parse_tsv(&tsv, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes, *rx, *ry, tess_tol, 24)
            });
            let h_strip_eng = s.spawn(|| {
                let (strip, sry) = strip_opt.as_ref()?;
                let proc2 = pad_white(&preprocess_crop_around(strip, tess_scale, rel_x, *sry), PAD);
                let png2 = encode_png(&proc2);
                let tsv2 = run_tesseract_lang(&png2, "eng", "6", true)?;
                let boxes2 = parse_tsv(&tsv2, tess_scale_i, PAD as i32, 45.0);
                hit_test_candidate(&boxes2, rel_x, *sry, tess_tol, 18)
            });
            let h_strip_def = s.spawn(|| {
                if def_lang == "eng" {
                    return None;
                }
                let (strip, sry) = strip_opt.as_ref()?;
                let proc2 = pad_white(&preprocess_crop_around(strip, tess_scale, rel_x, *sry), PAD);
                let png2 = encode_png(&proc2);
                let tsv2 = run_tesseract_lang(&png2, def_lang, "6", true)?;
                let boxes2 = parse_tsv(&tsv2, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes2, rel_x, *sry, tess_tol, 22)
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

        // Phase 2: adaptive binarization + white-text mask + sparse full-crop (--psm 11)
        std::thread::scope(|s| {
            let h_bin = s.spawn(|| {
                let (strip, sry) = strip_opt.as_ref()?;
                let bin = pad_white(&binarize_crop_adaptive(strip, tess_scale), PAD);
                let bin_png = encode_png(&bin);
                let tsv_bin = run_tesseract_lang(&bin_png, def_lang, "6", true)?;
                let boxes_bin = parse_tsv(&tsv_bin, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes_bin, rel_x, *sry, tess_tol, 20)
            });
            let h_wm = s.spawn(|| {
                let (strip, sry) = strip_opt.as_ref()?;
                let wm2 = pad_white(&extract_white_text_mask(strip, tess_scale), PAD);
                let wm2_png = encode_png(&wm2);
                let tsv_wm = run_tesseract_lang(&wm2_png, def_lang, "6", true)?;
                let boxes_wm = parse_tsv(&tsv_wm, tess_scale_i, PAD as i32, 15.0);
                hit_test_candidate(&boxes_wm, rel_x, *sry, tess_tol, 18)
            });
            let h_full_eng = s.spawn(|| {
                let scale = if dpi_mult >= 2 { 1 } else { 2 };
                let proc1 = pad_white(&preprocess_crop_around(crop, scale, rel_x, rel_y), PAD);
                let png1 = encode_png(&proc1);
                let tsv = run_tesseract_lang(&png1, "eng", "11", true)?;
                let boxes = parse_tsv(&tsv, scale as i32, PAD as i32, 45.0);
                hit_test_candidate(&boxes, rel_x, rel_y, full_tol, 16)
            });
            let h_full_def = s.spawn(|| {
                if def_lang == "eng" {
                    return None;
                }
                let scale = if dpi_mult >= 2 { 1 } else { 2 };
                let proc1 = pad_white(&preprocess_crop_around(crop, scale, rel_x, rel_y), PAD);
                let png1 = encode_png(&proc1);
                let tsv = run_tesseract_lang(&png1, def_lang, "11", true)?;
                let boxes = parse_tsv(&tsv, scale as i32, PAD as i32, 15.0);
                hit_test_candidate(&boxes, rel_x, rel_y, full_tol, 20)
            });

            for h in [h_bin, h_wm, h_full_eng, h_full_def] {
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
#[allow(dead_code)]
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
        let has_weird = tok
            .chars()
            .any(|c| ('\u{00c0}'..='\u{024f}').contains(&c) || matches!(c, '|' | ')' | '(' | ']' | '[' | '_' | '℃' | '《' | '》'));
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

#[allow(dead_code)]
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
    weird * 4 >= total || score_ocr_text(trimmed) < (total as i32)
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
    let scale = if img.width().min(img.height()) < 220 {
        3
    } else if img.width().min(img.height()) < 600 {
        2
    } else {
        1
    };
    let gray = pad_white(&preprocess_crop(&img, scale), 12);
    let raw = run_tesseract(&encode_png(&gray), "6", false)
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

pub async fn capture_interactive_area() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        if is_wayland()
            && matches!(desktop_env().as_str(), "sway" | "hyprland")
            && which("grim")
            && which("slurp")
        {
            if let Ok(g) = Command::new("slurp").output() {
                if g.status.success() {
                    let geom = String::from_utf8_lossy(&g.stdout).trim().to_string();
                    let out = std::env::temp_dir()
                        .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
                    if Command::new("grim")
                        .args(["-g", &geom, out.to_str()?])
                        .status()
                        .ok()?
                        .success()
                    {
                        return Some(out);
                    }
                }
            }
        }

        if !is_wayland() && which("scrot") {
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            if Command::new("scrot")
                .args(["-s", out.to_str()?])
                .status()
                .ok()?
                .success()
            {
                return Some(out);
            }
        }

        // Try native area screenshot tools if installed (instant interactive region selection)
        if which("gnome-screenshot") {
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            let out_c = out.clone();
            let ok = tokio::task::spawn_blocking(move || {
                Command::new("gnome-screenshot")
                    .args(["-a", "-f"])
                    .arg(&out_c)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false);
            if ok && out.exists() {
                return Some(out);
            }
        }

        if which("spectacle") {
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            let out_c = out.clone();
            let ok = tokio::task::spawn_blocking(move || {
                Command::new("spectacle")
                    .args(["-b", "-n", "-r", "-o"])
                    .arg(&out_c)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false);
            if ok && out.exists() {
                return Some(out);
            }
        }

        // XDG Desktop Portal Screenshot (Ubuntu GNOME Wayland, KDE, X11)
        let conn = zbus::Connection::session().await.ok()?;
        let sender = conn
            .unique_name()?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let token = format!(
            "hd_shot_{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

        let req_proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            req_path.as_str(),
            "org.freedesktop.portal.Request",
        )
        .await
        .ok()?;
        let mut stream = req_proxy.receive_signal("Response").await.ok()?;

        let proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Screenshot",
        )
        .await
        .ok()?;
        let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
        opts.insert("handle_token", Value::from(token.as_str()));
        opts.insert("interactive", Value::from(true));
        let _: OwnedObjectPath = proxy.call("Screenshot", &("", opts)).await.ok()?;

        let msg = tokio::time::timeout(std::time::Duration::from_secs(60), stream.next())
            .await
            .ok()??;
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().ok()?;
        if code != 0 {
            return None;
        }
        let uri_str = results.get("uri").and_then(|v| {
            v.downcast_ref::<zbus::zvariant::Str>()
                .ok()
                .map(|s| s.as_str().to_string())
                .or_else(|| String::try_from(v.try_clone().ok()?).ok())
        })?;
        let parsed = url::Url::parse(&uri_str).ok()?;
        parsed.to_file_path().ok()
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
            Some(out)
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
            },
            HitCandidate {
                word: "convert".into(),
                direct: true,
                weight: 28,
            },
            HitCandidate {
                word: "convert".into(),
                direct: true,
                weight: 24,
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
            },
            HitCandidate {
                word: "lnternet".into(),
                direct: true,
                weight: 20,
            },
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 24,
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
        }];
        let hints = HoverOcrHints {
            is_desktop: true,
            uia_words: vec!["Internet".into(), "Explorer".into()],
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
        }];
        assert_eq!(has_consensus_early_return(&single), None);

        let disagree = vec![
            HitCandidate {
                word: "Internee".into(),
                direct: true,
                weight: 18,
            },
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 18,
            },
        ];
        assert_eq!(has_consensus_early_return(&disagree), None);

        let agree = vec![
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 18,
            },
            HitCandidate {
                word: "Internet".into(),
                direct: true,
                weight: 18,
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
}
