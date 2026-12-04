//! Local Tesseract OCR: interactive area screenshot + fast dark-mode-aware hover word hit-test.

#[cfg(target_os = "linux")]
use futures_util::StreamExt;
use image::{imageops, DynamicImage, GrayImage, Luma, RgbImage};
use regex::Regex;
#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

#[cfg(target_os = "linux")]
use super::{desktop_env, is_wayland, which};

const PUNCT_STRIP: &[char] = &[
    ' ', '\t', '\r', '\n', '.', ',', ';', ':', '!', '?', '"', '\'', '(', ')', '[', ']', '{', '}',
    '<', '>', '«', '»', '“', '”', '‘', '’', '/', '\\', '|', '`', '~', '@', '#', '$', '%', '^',
    '&', '*', '+', '=', '—', '–', '-', '_', '•', '·', '‧', '∙', '°', '¬', '¦', '§', '¨', '…',
    '「', '」', '『', '』', '【', '】', '《', '》', '、', '，', '。', '；', '：', '！', '？',
];

/// Clean OCR noise characters (e.g. `æ`, `•`, `#`, `_`) that frequently stick to English words
/// when an OCR engine misreads wallpaper texture or drop-shadows next to glyphs.
fn clean_word_token(raw: &str) -> String {
    let mut s = raw.trim().trim_matches(PUNCT_STRIP).to_string();
    if s.is_empty() {
        return s;
    }
    let has_cjk = s.chars().any(is_cjk);
    let ascii_alpha = s.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let total = s.chars().count();
    // For predominantly ASCII-Latin words, strip sticky OCR edge/interior artifacts
    // (such as "Internetæ" -> "Internet", "COnvet#_" -> "COnvet", "ntet•net" -> "ntetnet").
    if !has_cjk && ascii_alpha >= 2 && ascii_alpha * 10 >= total * 6 {
        let is_latin_noise = |c: char| {
            matches!(
                c,
                'æ' | 'Æ'
                    | 'œ'
                    | 'Œ'
                    | 'ß'
                    | '•'
                    | '·'
                    | '#'
                    | '_'
                    | '|'
                    | '`'
                    | '~'
                    | '*'
                    | '\''
                    | '’'
                    | '‘'
                    | '“'
                    | '”'
            ) || PUNCT_STRIP.contains(&c)
        };
        s = s.trim_matches(is_latin_noise).to_string();
        // Remove interior bullet/hash/underscore noise injected between letters
        if s.chars().any(|c| matches!(c, '•' | '·' | '#' | '¦')) {
            s = s
                .chars()
                .filter(|&c| !matches!(c, '•' | '·' | '#' | '¦'))
                .collect();
        }
        s = s.trim_matches(is_latin_noise).to_string();
    }
    s
}

#[derive(Debug, Clone, Default)]
pub struct HoverOcrHints {
    /// True when the cursor is over the desktop wallpaper / desktop icon list.
    #[allow(dead_code)]
    pub is_desktop: bool,
    /// Optional candidate words from OS Accessibility (e.g. Windows UIA element Name)
    /// used to fuzzy-correct minor 1-2 char OCR errors such as "Internee" -> "Internet".
    pub uia_words: Vec<String>,
}

#[derive(Debug, Clone)]
struct OcrBox {
    text: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn preprocess_crop_around(rgb: &RgbImage, scale: u32, focus_x: i32, focus_y: i32) -> GrayImage {
    let mut gray = imageops::grayscale(rgb);
    let w = gray.width() as i32;
    let h = gray.height() as i32;
    if w == 0 || h == 0 {
        return gray;
    }
    // Determine dark-vs-light polarity from the local neighborhood around the cursor
    // so a dark sidebar or light toolbar elsewhere in the crop never flips inversion.
    let x0 = (focus_x - 75).clamp(0, w - 1) as u32;
    let x1 = (focus_x + 75).clamp(0, w - 1) as u32;
    let y0 = (focus_y - 18).clamp(0, h - 1) as u32;
    let y1 = (focus_y + 18).clamp(0, h - 1) as u32;
    let mut local_sum: u64 = 0;
    let mut local_cnt: u64 = 0;
    for y in y0..=y1 {
        for x in x0..=x1 {
            local_sum += gray.get_pixel(x, y).0[0] as u64;
            local_cnt += 1;
        }
    }
    let mean = local_sum as f64 / local_cnt.max(1) as f64;
    if mean < 128.0 {
        imageops::invert(&mut gray);
    }
    // Simple contrast stretch
    let (mut min_v, mut max_v) = (255u8, 0u8);
    for p in gray.pixels() {
        min_v = min_v.min(p.0[0]);
        max_v = max_v.max(p.0[0]);
    }
    if max_v > min_v + 10 {
        let range = (max_v - min_v) as f32;
        for p in gray.pixels_mut() {
            let v = (((p.0[0].saturating_sub(min_v)) as f32 / range) * 255.0).clamp(0.0, 255.0);
            *p = Luma([v as u8]);
        }
    }
    if scale > 1 {
        imageops::resize(
            &gray,
            gray.width() * scale,
            gray.height() * scale,
            imageops::FilterType::Lanczos3,
        )
    } else {
        gray
    }
}

fn preprocess_crop(rgb: &RgbImage, scale: u32) -> GrayImage {
    preprocess_crop_around(rgb, scale, (rgb.width() / 2) as i32, (rgb.height() / 2) as i32)
}

fn encode_png(gray: &GrayImage) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    let _ = DynamicImage::ImageLuma8(gray.clone()).write_to(&mut buf, image::ImageFormat::Png);
    buf.into_inner()
}

/// Extract bright, low-saturation text (e.g. white desktop icon labels, subtitles,
/// HUD overlays) on colored/textured photo wallpapers as crisp black ink on white.
/// Requires nearby dark shadow/contrast pixels in the original image so large bright
/// wallpaper patches (sky, clouds, sun glare) are rejected.
fn extract_white_text_mask(rgb: &RgbImage, scale: u32) -> GrayImage {
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return GrayImage::new(0, 0);
    }

    // Precompute luminance & dark-shadow halo support on the unscaled image.
    // White UI text over wallpapers always has dark drop-shadow or dark background pixels
    // within a 3px radius; flat bright wallpaper regions do not.
    let ow_u = ow as usize;
    let oh_u = oh as usize;
    let mut lum_orig = vec![0u16; ow_u * oh_u];
    for (x, y, px) in rgb.enumerate_pixels() {
        let r = px.0[0] as u32;
        let g = px.0[1] as u32;
        let b = px.0[2] as u32;
        lum_orig[y as usize * ow_u + x as usize] = ((r * 299 + g * 587 + b * 114) / 1000) as u16;
    }

    let mut has_dark_halo = vec![false; ow_u * oh_u];
    let rad: isize = 3;
    for y in 0..oh_u {
        let y0 = (y as isize - rad).max(0) as usize;
        let y1 = (y as isize + rad).min(oh_u as isize - 1) as usize;
        for x in 0..ow_u {
            let cur_lum = lum_orig[y * ow_u + x];
            if cur_lum <= 150 {
                continue;
            }
            let x0 = (x as isize - rad).max(0) as usize;
            let x1 = (x as isize + rad).min(ow_u as isize - 1) as usize;
            let mut min_nb = 255u16;
            'nb: for ny in y0..=y1 {
                let row = ny * ow_u;
                for nx in x0..=x1 {
                    let v = lum_orig[row + nx];
                    if v < min_nb {
                        min_nb = v;
                        if min_nb + 45 < cur_lum {
                            break 'nb;
                        }
                    }
                }
            }
            if min_nb + 45 < cur_lum {
                has_dark_halo[y * ow_u + x] = true;
            }
        }
    }

    let scale_u = scale.max(1);
    let scaled = if scale_u > 1 {
        imageops::resize(
            rgb,
            ow * scale_u,
            oh * scale_u,
            imageops::FilterType::Lanczos3,
        )
    } else {
        rgb.clone()
    };
    let (w, h) = scaled.dimensions();
    let mut out = GrayImage::new(w, h);
    for (x, y, px) in scaled.enumerate_pixels() {
        let r = px.0[0] as u32;
        let g = px.0[1] as u32;
        let b = px.0[2] as u32;
        let lum = (r * 299 + g * 587 + b * 114) / 1000;
        let sat = r.max(g).max(b) - r.min(g).min(b);
        let ox = ((x / scale_u) as usize).min(ow_u - 1);
        let oy = ((y / scale_u) as usize).min(oh_u - 1);
        let is_white_text = lum > 175 && sat < 60 && has_dark_halo[oy * ow_u + ox];
        out.put_pixel(x, y, Luma([if is_white_text { 0 } else { 255 }]));
    }
    out
}

/// Fast local adaptive binarization using an integral image (summed-area table).
/// Produces crisp black text on white background even on low-contrast or textured
/// backgrounds (e.g. white desktop icon labels over a photo wallpaper).
#[allow(dead_code)]
fn binarize_crop_adaptive(rgb: &RgbImage, scale: u32) -> GrayImage {
    let gray0 = imageops::grayscale(rgb);
    let gray = if scale > 1 {
        imageops::resize(
            &gray0,
            gray0.width() * scale,
            gray0.height() * scale,
            imageops::FilterType::Lanczos3,
        )
    } else {
        gray0
    };
    let w = gray.width() as usize;
    let h = gray.height() as usize;
    if w == 0 || h == 0 {
        return gray;
    }

    let total: u64 = gray.pixels().map(|p| p.0[0] as u64).sum();
    let global_mean = total as f64 / (w * h) as f64;
    let light_text = global_mean < 140.0;

    // Build 1-padded integral image of size (w + 1) x (h + 1)
    let stride = w + 1;
    let mut sat = vec![0u64; stride * (h + 1)];
    for y in 0..h {
        let mut row_sum = 0u64;
        for x in 0..w {
            row_sum += gray.get_pixel(x as u32, y as u32).0[0] as u64;
            sat[(y + 1) * stride + (x + 1)] = sat[y * stride + (x + 1)] + row_sum;
        }
    }

    let radius = (8 * scale.max(1)) as isize;
    let bias: i32 = 16;
    let mut out = GrayImage::new(w as u32, h as u32);
    for y in 0..h {
        let y0 = (y as isize - radius).max(0) as usize;
        let y1 = (y as isize + radius + 1).min(h as isize) as usize;
        for x in 0..w {
            let x0 = (x as isize - radius).max(0) as usize;
            let x1 = (x as isize + radius + 1).min(w as isize) as usize;
            let area = ((x1 - x0) * (y1 - y0)).max(1) as u64;
            let sum = sat[y1 * stride + x1] + sat[y0 * stride + x0]
                - sat[y0 * stride + x1]
                - sat[y1 * stride + x0];
            let local_mean = (sum / area) as i32;
            let v = gray.get_pixel(x as u32, y as u32).0[0] as i32;
            let is_ink = if light_text {
                v > local_mean + bias
            } else {
                v < local_mean - bias
            };
            out.put_pixel(x as u32, y as u32, Luma([if is_ink { 0 } else { 255 }]));
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn encode_rgb_png_scaled(rgb: &RgbImage, scale: u32) -> (Vec<u8>, u32, u32) {
    let resized = if scale > 1 {
        imageops::resize(
            rgb,
            rgb.width() * scale,
            rgb.height() * scale,
            imageops::FilterType::Lanczos3,
        )
    } else {
        rgb.clone()
    };
    let (w, h) = (resized.width(), resized.height());
    let mut buf = Cursor::new(Vec::new());
    let _ = DynamicImage::ImageRgb8(resized).write_to(&mut buf, image::ImageFormat::Png);
    (buf.into_inner(), w, h)
}

/// Add a crisp white border around a grayscale image before passing it to Tesseract.
/// Tesseract accuracy degrades sharply when glyphs touch image edges.
fn pad_white(gray: &GrayImage, pad: u32) -> GrayImage {
    if pad == 0 {
        return gray.clone();
    }
    let mut out = GrayImage::from_pixel(
        gray.width() + pad * 2,
        gray.height() + pad * 2,
        Luma([255]),
    );
    imageops::overlay(&mut out, gray, pad as i64, pad as i64);
    out
}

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

fn is_cjk(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FFF).contains(&cp) || (0x3040..=0x30FF).contains(&cp) || (0xAC00..=0xD7AF).contains(&cp)
}

fn refine_word(b: &OcrBox, rel_x: i32) -> String {
    let chars: Vec<char> = b.text.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    // 1. Long CJK phrase: pick 3-4 chars centered around cursor
    if chars.len() > 5 && chars.iter().any(|&c| is_cjk(c)) {
        let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
        let idx = (ratio * chars.len() as f32) as usize;
        let start = idx.saturating_sub(1);
        let end = (start + 4).min(chars.len());
        return chars[start..end].iter().collect();
    }
    // 2. Compound tokens like "README.md", "dismiss/crash", "hover_lookup", "foo-bar":
    //    split on separators and pick the exact sub-word under rel_x.
    let is_sep = |c: char| matches!(c, '.' | '/' | '\\' | '_' | '-' | ':' | ';' | ',' | '(' | ')' | '[' | ']');
    if chars.iter().any(|&c| is_sep(c)) {
        let mut segs: Vec<(usize, usize, String)> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            while i < chars.len() && is_sep(chars[i]) {
                i += 1;
            }
            let start = i;
            while i < chars.len() && !is_sep(chars[i]) {
                i += 1;
            }
            if i > start {
                let s: String = chars[start..i].iter().collect();
                if s.chars().any(|c| c.is_alphabetic() || is_cjk(c)) {
                    segs.push((start, i, s));
                }
            }
        }
        if !segs.is_empty() {
            let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
            let target_idx = (ratio * chars.len() as f32) as usize;
            if let Some((_, _, hit)) = segs
                .iter()
                .find(|(s, e, _)| target_idx >= *s && target_idx < *e)
                .or_else(|| {
                    segs.iter().min_by_key(|(s, e, _)| {
                        let mid = (*s + *e) / 2;
                        mid.abs_diff(target_idx)
                    })
                })
            {
                return hit.clone();
            }
        }
    }
    b.text.clone()
}

fn is_strong_hit(word: &str) -> bool {
    if word.chars().any(is_cjk) {
        return true;
    }
    word.chars().filter(|c| c.is_alphabetic()).count() >= 2
}

#[derive(Debug, Clone)]
struct HitCandidate {
    word: String,
    direct: bool,
    weight: i32,
}

fn normalize_vote_key(word: &str) -> String {
    clean_word_token(word).to_lowercase()
}

fn keys_equivalent(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    // Treat leading 'l' vs 'i' confusion (common when zh-Hans OCR reads English "Internet" as "lnternet")
    // as the same vote bucket for ASCII words of length >= 4.
    if a.len() == b.len()
        && a.len() >= 4
        && a.is_ascii()
        && b.is_ascii()
        && a[1..] == b[1..]
    {
        let ab = a.as_bytes()[0];
        let bb = b.as_bytes()[0];
        if (ab == b'i' && bb == b'l') || (ab == b'l' && bb == b'i') {
            return true;
        }
    }
    false
}

fn levenshtein_ascii_ci(a: &str, b: &str) -> usize {
    let aa: Vec<u8> = a.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let bb: Vec<u8> = b.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let m = aa.len();
    let n = bb.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if aa[i - 1] == bb[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

fn pick_preferred_surface(current: &str, candidate: &str, cur_w: i32, cand_w: i32) -> bool {
    // Prefer leading 'I' over leading 'l' when words are otherwise identical (e.g. "Internet" > "lnternet")
    if current.len() == candidate.len()
        && current.is_ascii()
        && candidate.is_ascii()
        && current.len() >= 4
        && current[1..].eq_ignore_ascii_case(&candidate[1..])
    {
        if current.starts_with('l') && candidate.starts_with('I') {
            return true;
        }
        if current.starts_with('I') && candidate.starts_with('l') {
            return false;
        }
    }
    let cur_sc = score_ocr_text(current) + cur_w;
    let cand_sc = score_ocr_text(candidate) + cand_w;
    cand_sc > cur_sc
}

struct VoteGroup {
    key: String,
    rep: String,
    rep_weight: i32,
    votes: usize,
    total_weight: i32,
    has_direct: bool,
}

fn build_vote_groups(candidates: &[HitCandidate]) -> Vec<VoteGroup> {
    let mut groups: Vec<VoteGroup> = Vec::new();
    for c in candidates {
        let cleaned = clean_word_token(&c.word);
        if cleaned.is_empty() {
            continue;
        }
        let key = normalize_vote_key(&cleaned);
        if key.is_empty() {
            continue;
        }
        if let Some(g) = groups.iter_mut().find(|g| keys_equivalent(&g.key, &key)) {
            g.votes += 1;
            g.total_weight += c.weight;
            g.has_direct |= c.direct;
            if pick_preferred_surface(&g.rep, &cleaned, g.rep_weight, c.weight) {
                g.rep = cleaned;
                g.rep_weight = c.weight;
                g.key = key;
            }
        } else {
            groups.push(VoteGroup {
                key,
                rep: cleaned,
                rep_weight: c.weight,
                votes: 1,
                total_weight: c.weight,
                has_direct: c.direct,
            });
        }
    }
    groups
}

/// Early return only when at least 2 independent passes agree on a clean, substantial word.
fn has_consensus_early_return(candidates: &[HitCandidate]) -> Option<String> {
    if candidates.len() < 2 {
        return None;
    }
    let groups = build_vote_groups(candidates);
    let best = groups.iter().max_by_key(|g| (g.votes, g.total_weight))?;
    let char_len = best.rep.chars().count();
    let substantial = best.rep.chars().any(is_cjk) || char_len >= 3;
    if best.votes >= 2
        && best.has_direct
        && substantial
        && is_strong_hit(&best.rep)
        && !looks_garbled_latin(&best.rep)
    {
        return Some(best.rep.clone());
    }
    None
}

fn select_best_candidate(candidates: &[HitCandidate], hints: &HoverOcrHints) -> Option<String> {
    let groups = build_vote_groups(candidates);
    if groups.is_empty() {
        return None;
    }

    // Score each vote group: consensus votes + pass weights + completeness + UIA alignment - fragment penalty
    let mut scores: Vec<(i32, String)> = Vec::with_capacity(groups.len());
    for i in 0..groups.len() {
        let g = &groups[i];
        let mut sc: i32 = (g.votes as i32) * 100 + g.total_weight;
        if g.has_direct {
            sc += 30;
        }
        if is_strong_hit(&g.rep) {
            sc += 40;
        } else {
            sc -= 50;
        }
        let len = g.rep.chars().count().min(24) as i32;
        sc += len * 4;
        sc += score_ocr_text(&g.rep);
        // Valid CJK hits (often 1-2 chars) must not lose to longer ASCII hallucinations
        // from pure-`eng` passes (e.g. `eng` misreading Chinese strokes as "Rina" or "AS").
        if g.has_direct && g.rep.chars().any(is_cjk) {
            sc += 50;
        }
        if looks_garbled_latin(&g.rep) {
            sc -= 60;
        }

        // Fragment suppression: if this group is a strict substring of a longer clean candidate
        // (e.g. "Ve" vs "convert", "nternet" vs "Internet"), penalize the fragment and boost the full word.
        let mut is_fragment = false;
        let mut absorbs_fragment = false;
        for (j, other) in groups.iter().enumerate() {
            if i == j {
                continue;
            }
            if g.key.len() < other.key.len()
                && g.key.len() >= 2
                && other.key.contains(&g.key)
                && !looks_garbled_latin(&other.rep)
            {
                is_fragment = true;
            }
            if other.key.len() < g.key.len()
                && other.key.len() >= 2
                && g.key.contains(&other.key)
                && !looks_garbled_latin(&g.rep)
            {
                absorbs_fragment = true;
            }
        }
        if is_fragment {
            sc -= 35;
        }
        if absorbs_fragment {
            sc += 30;
        }

        // Optional UIA accessible-name alignment (fixes 1-2 char errors like "Internee" -> "Internet")
        let mut final_word = g.rep.clone();
        if !hints.uia_words.is_empty() {
            if let Some(exact) = hints
                .uia_words
                .iter()
                .find(|u| u.eq_ignore_ascii_case(&g.rep))
            {
                sc += 160;
                final_word = exact.clone();
            } else if g.rep.is_ascii() && g.rep.len() >= 4 {
                let mut best_uia: Option<(usize, &String)> = None;
                for u in &hints.uia_words {
                    if !u.is_ascii() || u.len() < 4 {
                        continue;
                    }
                    let dist = levenshtein_ascii_ci(&g.rep, u);
                    let max_len = g.rep.len().max(u.len());
                    if dist <= 2 && dist * 3 <= max_len {
                        if best_uia.map(|(bd, _)| dist < bd).unwrap_or(true) {
                            best_uia = Some((dist, u));
                        }
                    }
                }
                if let Some((dist, u)) = best_uia {
                    sc += if dist == 1 { 140 } else { 110 };
                    final_word = u.clone();
                }
            }
        }

        scores.push((sc, final_word));
    }

    // Break ties deterministically in favor of higher score, then longer word
    scores
        .into_iter()
        .max_by_key(|(sc, w)| (*sc, w.chars().count()))
        .map(|(_, w)| w)
}

/// Merge tightly-touching horizontal Latin/alphanumeric OCR fragments on the same line
/// (e.g. when an engine splits a single word at a low-contrast stroke), without merging
/// distinct space-separated words or CJK phrases.
fn merge_tight_fragments(boxes: &[OcrBox]) -> Vec<OcrBox> {
    if boxes.len() <= 1 {
        return boxes.to_vec();
    }
    let mut sorted = boxes.to_vec();
    sorted.sort_by_key(|b| (b.y / 6, b.x));
    let mut merged: Vec<OcrBox> = Vec::with_capacity(sorted.len());

    for b in sorted {
        let can_merge = if let Some(prev) = merged.last() {
            let y_top = prev.y.max(b.y);
            let y_bot = (prev.y + prev.h).min(b.y + b.h);
            let overlap = (y_bot - y_top).max(0);
            let min_h = prev.h.min(b.h).max(1);
            let gap = b.x - (prev.x + prev.w);
            let has_tiny_frag =
                prev.text.chars().count() <= 2 || b.text.chars().count() <= 2;
            let both_latin = !prev.text.chars().any(is_cjk)
                && !b.text.chars().any(is_cjk)
                && prev.text.chars().all(|c| c.is_alphanumeric())
                && b.text.chars().all(|c| c.is_alphanumeric());
            // Only merge strictly touching/overlapping tiny fragments (gap <= 1px) so
            // normal space-separated words (often 3-5px apart) are never glued together.
            both_latin && has_tiny_frag && overlap * 2 >= min_h && gap >= -2 && gap <= 1
        } else {
            false
        };

        if can_merge {
            if let Some(prev) = merged.last_mut() {
                let right = (prev.x + prev.w).max(b.x + b.w);
                let top = prev.y.min(b.y);
                let bot = (prev.y + prev.h).max(b.y + b.h);
                prev.text.push_str(&b.text);
                prev.w = (right - prev.x).max(1);
                prev.y = top;
                prev.h = (bot - top).max(1);
            }
        } else {
            merged.push(b);
        }
    }
    merged
}

fn hit_test_candidate(
    boxes: &[OcrBox],
    rel_x: i32,
    rel_y: i32,
    tol: i32,
    weight: i32,
) -> Option<HitCandidate> {
    let boxes = merge_tight_fragments(boxes);

    let direct: Vec<&OcrBox> = boxes
        .iter()
        .filter(|b| {
            rel_x >= b.x - tol
                && rel_x <= b.x + b.w + tol
                && rel_y >= b.y - tol
                && rel_y <= b.y + b.h + tol
        })
        .collect();
    if let Some(best) = direct.into_iter().min_by_key(|b| {
        let dx = (b.x + b.w / 2 - rel_x) as i64;
        let dy = (b.y + b.h / 2 - rel_y) as i64;
        dx * dx + dy * dy
    }) {
        let mut word = clean_word_token(&refine_word(best, rel_x));
        // Tesseract `chi_sim` emits one CJK character per TSV box. When the cursor lands on
        // a single CJK char, pair it with its immediate same-line CJK neighbor (if tightly
        // adjacent) so hovering over Chinese words yields a 2-char word instead of 1 char.
        if word.chars().count() == 1 && word.chars().all(is_cjk) {
            let max_gap = best.h.max(12);
            let same_row = |other: &OcrBox| {
                let y_top = best.y.max(other.y);
                let y_bot = (best.y + best.h).min(other.y + other.h);
                (y_bot - y_top) * 2 >= best.h.min(other.h).max(1)
            };
            let right_nb = boxes
                .iter()
                .filter(|o| {
                    o.x > best.x
                        && o.x - (best.x + best.w) <= max_gap
                        && same_row(o)
                        && o.text.chars().any(is_cjk)
                })
                .min_by_key(|o| o.x);
            let left_nb = boxes
                .iter()
                .filter(|o| {
                    o.x < best.x
                        && best.x - (o.x + o.w) <= max_gap
                        && same_row(o)
                        && o.text.chars().any(is_cjk)
                })
                .max_by_key(|o| o.x);
            if let Some(r) = right_nb {
                let r_ch: String = r.text.chars().filter(|&c| is_cjk(c)).take(1).collect();
                if !r_ch.is_empty() {
                    word.push_str(&r_ch);
                }
            } else if let Some(l) = left_nb {
                let l_ch: String = l.text.chars().rev().filter(|&c| is_cjk(c)).take(1).collect();
                if !l_ch.is_empty() {
                    word = format!("{l_ch}{word}");
                }
            }
        }
        if !word.is_empty() {
            return Some(HitCandidate {
                word,
                direct: true,
                weight,
            });
        }
    }

    // Same-line fallback: only accept substantial words (CJK or >=2 Latin letters)
    // so stray single-character OCR noise near the cursor is never returned as a false hit.
    let same_line: Vec<&OcrBox> = boxes
        .iter()
        .filter(|b| rel_y >= b.y - 10 && rel_y <= b.y + b.h + 10)
        .collect();
    if let Some(best) = same_line
        .into_iter()
        .min_by_key(|b| (rel_x - b.x).abs().min((rel_x - (b.x + b.w)).abs()))
    {
        let dx = (rel_x - best.x).abs().min((rel_x - (best.x + best.w)).abs());
        if dx <= 28 {
            let word = clean_word_token(&refine_word(best, rel_x));
            if is_strong_hit(&word) {
                return Some(HitCandidate {
                    word,
                    direct: false,
                    weight: weight - 5,
                });
            }
        }
    }
    None
}

/// Fallback hit-test for when the cursor rests on an icon graphic above its label:
/// finds the closest substantial label directly below rel_x inside the lower strip.
#[allow(dead_code)]
fn hit_test_below_icon(boxes: &[OcrBox], rel_x: i32, weight: i32) -> Option<HitCandidate> {
    let boxes = merge_tight_fragments(boxes);
    let best = boxes
        .iter()
        .filter(|b| rel_x >= b.x - 42 && rel_x <= b.x + b.w + 42)
        .filter(|b| is_strong_hit(&clean_word_token(&b.text)))
        .min_by_key(|b| {
            let cx = b.x + b.w / 2;
            let dx = (cx - rel_x).abs();
            // Prefer horizontally aligned labels closest to the top of the lower strip
            (dx / 8, b.y)
        })?;
    let word = clean_word_token(&refine_word(best, rel_x));
    if is_strong_hit(&word) {
        Some(HitCandidate {
            word,
            direct: false,
            weight,
        })
    } else {
        None
    }
}

#[cfg(test)]
fn hit_test(boxes: &[OcrBox], rel_x: i32, rel_y: i32, tol: i32) -> Option<String> {
    hit_test_candidate(boxes, rel_x, rel_y, tol, 10).map(|c| c.word)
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

#[cfg(target_os = "windows")]
mod win_ocr {
    use super::{
        binarize_crop_adaptive, clean_word_token, extract_white_text_mask, is_cjk,
        looks_garbled_latin, score_ocr_text, OcrBox,
    };
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::{OcrEngine, OcrResult};
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    struct CachedEngines {
        primary: Option<OcrEngine>,
        english: Option<OcrEngine>,
        chinese: Option<OcrEngine>,
    }

    // OcrEngine is an agile WinRT object (safe to call from MTA threads).
    unsafe impl Send for CachedEngines {}
    unsafe impl Sync for CachedEngines {}

    static ENGINES: OnceLock<CachedEngines> = OnceLock::new();

    fn find_engine_by_prefix(prefix: &str) -> Option<OcrEngine> {
        let langs = OcrEngine::AvailableRecognizerLanguages().ok()?;
        let n = langs.Size().unwrap_or(0);
        for i in 0..n {
            if let Ok(lang) = langs.GetAt(i) {
                if let Ok(tag) = lang.LanguageTag() {
                    if tag.to_string().to_ascii_lowercase().starts_with(prefix) {
                        if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&lang) {
                            return Some(eng);
                        }
                    }
                }
            }
        }
        None
    }

    fn get_engines() -> &'static CachedEngines {
        ENGINES.get_or_init(|| {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let primary = OcrEngine::TryCreateFromUserProfileLanguages().ok().or_else(|| {
                let langs = OcrEngine::AvailableRecognizerLanguages().ok()?;
                if langs.Size().unwrap_or(0) > 0 {
                    let first = langs.GetAt(0).ok()?;
                    OcrEngine::TryCreateFromLanguage(&first).ok()
                } else {
                    None
                }
            });

            let primary_tag = primary
                .as_ref()
                .and_then(|e| e.RecognizerLanguage().ok())
                .and_then(|l| l.LanguageTag().ok())
                .map(|s| s.to_string().to_ascii_lowercase())
                .unwrap_or_default();

            let english = if primary_tag.starts_with("en") {
                None
            } else {
                find_engine_by_prefix("en")
            };

            let chinese = if primary_tag.starts_with("zh") {
                None
            } else {
                find_engine_by_prefix("zh-hans").or_else(|| find_engine_by_prefix("zh"))
            };

            CachedEngines {
                primary,
                english,
                chinese,
            }
        })
    }

    fn ocr_result_text(res: &OcrResult) -> String {
        if let Ok(lines) = res.Lines() {
            let mut out = Vec::new();
            for i in 0..lines.Size().unwrap_or(0) {
                if let Ok(line) = lines.GetAt(i) {
                    if let Ok(t) = line.Text() {
                        let s = t.to_string();
                        if !s.trim().is_empty() {
                            out.push(s);
                        }
                    }
                }
            }
            return out.join("\n").trim().to_string();
        }
        res.Text()
            .map(|s| s.to_string().trim().to_string())
            .unwrap_or_default()
    }

    fn recognize_rgba(rgba: &image::RgbaImage, try_all_langs: bool) -> Option<OcrResult> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let engines = get_engines();
        let primary = engines.primary.as_ref()?;

        let (w, h) = rgba.dimensions();
        if w == 0 || h == 0 {
            return None;
        }
        let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for px in rgba.pixels() {
            bgra.push(px[2]);
            bgra.push(px[1]);
            bgra.push(px[0]);
            bgra.push(px[3]);
        }

        let writer = DataWriter::new().ok()?;
        writer.WriteBytes(&bgra).ok()?;
        let ibuf = writer.DetachBuffer().ok()?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &ibuf,
            BitmapPixelFormat::Bgra8,
            w as i32,
            h as i32,
            BitmapAlphaMode::Premultiplied,
        )
        .ok()?;

        let mut best_res = primary.RecognizeAsync(&bitmap).ok()?.join().ok()?;
        let mut best_text = ocr_result_text(&best_res);
        let mut best_score = score_ocr_text(&best_text);

        let cjk_count = best_text.chars().filter(|&c| is_cjk(c)).count();
        let latin_count = best_text.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if try_all_langs
            || cjk_count == 0
            || latin_count >= cjk_count
            || looks_garbled_latin(&best_text)
        {
            if let Some(ref en_eng) = engines.english {
                if let Ok(op) = en_eng.RecognizeAsync(&bitmap) {
                    if let Ok(en_res) = op.join() {
                        let en_txt = ocr_result_text(&en_res);
                        let en_score = score_ocr_text(&en_txt);
                        if !en_txt.is_empty() && en_score >= best_score {
                            best_res = en_res;
                            best_text = en_txt;
                            best_score = en_score;
                        }
                    }
                }
            }
        }

        // If profile language is non-Chinese (e.g. en-GB) and zh-Hans is installed,
        // also try Chinese when doing full screenshot OCR or when Latin output looks garbled.
        if let Some(ref zh_eng) = engines.chinese {
            if try_all_langs || best_text.is_empty() || looks_garbled_latin(&best_text) {
                if let Ok(op) = zh_eng.RecognizeAsync(&bitmap) {
                    if let Ok(zh_res) = op.join() {
                        let zh_txt = ocr_result_text(&zh_res);
                        let zh_score = score_ocr_text(&zh_txt);
                        if !zh_txt.is_empty() && zh_score > best_score {
                            best_res = zh_res;
                        }
                    }
                }
            }
        }

        Some(best_res)
    }

    pub fn ocr_file(path: &PathBuf) -> Option<String> {
        let mut rgb = image::open(path).ok()?.to_rgb8();
        let (w, h) = rgb.dimensions();
        if w == 0 || h == 0 {
            return None;
        }
        let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).min(4096);
        if w > max_dim || h > max_dim {
            let ratio = (max_dim as f32 / w.max(h) as f32).min(1.0);
            let nw = ((w as f32 * ratio).round() as u32).max(1);
            let nh = ((h as f32 * ratio).round() as u32).max(1);
            rgb = image::imageops::resize(&rgb, nw, nh, image::imageops::FilterType::Lanczos3);
        } else if w * 2 <= max_dim && h * 2 <= max_dim && (w < 1400 || h < 600) {
            let scale = 2u32;
            rgb = image::imageops::resize(
                &rgb,
                w * scale,
                h * scale,
                image::imageops::FilterType::Lanczos3,
            );
        }

        let rgba = image::DynamicImage::ImageRgb8(rgb.clone()).to_rgba8();
        let mut best_text = recognize_rgba(&rgba, true)
            .map(|r| ocr_result_text(&r))
            .unwrap_or_default();
        let mut best_score = score_ocr_text(&best_text);

        // If raw screenshot OCR failed or looks garbled (e.g. white text over busy photo),
        // retry with white-text mask and adaptive binarization and keep the best result.
        if best_text.is_empty() || looks_garbled_latin(&best_text) {
            for candidate_gray in [
                extract_white_text_mask(&rgb, 1),
                binarize_crop_adaptive(&rgb, 1),
            ] {
                let c_rgba = image::DynamicImage::ImageLuma8(candidate_gray).to_rgba8();
                if let Some(res) = recognize_rgba(&c_rgba, true) {
                    let txt = ocr_result_text(&res);
                    let sc = score_ocr_text(&txt);
                    if !txt.is_empty() && sc > best_score {
                        best_text = txt;
                        best_score = sc;
                    }
                }
            }
        }

        if best_text.is_empty() {
            None
        } else {
            Some(best_text)
        }
    }

    fn extract_boxes(res: &OcrResult, scale: i32) -> Option<Vec<OcrBox>> {
        let lines = res.Lines().ok()?;
        let mut boxes = Vec::new();
        for i in 0..lines.Size().unwrap_or(0) {
            let Ok(line) = lines.GetAt(i) else { continue };
            let Ok(words) = line.Words() else { continue };
            for j in 0..words.Size().unwrap_or(0) {
                let Ok(word) = words.GetAt(j) else { continue };
                let Ok(rect) = word.BoundingRect() else {
                    continue;
                };
                let Ok(raw_text) = word.Text() else { continue };
                let text = raw_text.to_string();
                let cleaned = clean_word_token(&text);
                if cleaned.is_empty() {
                    continue;
                }
                let x = rect.X as i32;
                let y = rect.Y as i32;
                let w = rect.Width as i32;
                let h = rect.Height as i32;
                if w <= 0 || h <= 0 {
                    continue;
                }
                let rw = (w / scale).max(1);
                let rh = (h / scale).max(1);
                if rh > 140 {
                    continue;
                }
                boxes.push(OcrBox {
                    text: cleaned.to_string(),
                    x: x / scale,
                    y: y / scale,
                    w: rw,
                    h: rh,
                });
            }
        }
        if boxes.is_empty() {
            None
        } else {
            Some(boxes)
        }
    }

    fn recognize_all_langs_rgba(rgba: &image::RgbaImage) -> Vec<OcrResult> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let engines = get_engines();
        let (w, h) = rgba.dimensions();
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for px in rgba.pixels() {
            bgra.push(px[2]);
            bgra.push(px[1]);
            bgra.push(px[0]);
            bgra.push(px[3]);
        }
        let Ok(writer) = DataWriter::new() else {
            return Vec::new();
        };
        if writer.WriteBytes(&bgra).is_err() {
            return Vec::new();
        }
        let Ok(ibuf) = writer.DetachBuffer() else {
            return Vec::new();
        };
        let Ok(bitmap) = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &ibuf,
            BitmapPixelFormat::Bgra8,
            w as i32,
            h as i32,
            BitmapAlphaMode::Premultiplied,
        ) else {
            return Vec::new();
        };

        let mut results = Vec::new();
        for eng_opt in [&engines.primary, &engines.english, &engines.chinese] {
            if let Some(ref eng) = eng_opt {
                if let Ok(op) = eng.RecognizeAsync(&bitmap) {
                    if let Ok(r) = op.join() {
                        results.push(r);
                    }
                }
            }
        }
        results
    }

    pub fn ocr_boxes_from_rgb(rgb: &image::RgbImage, scale: u32) -> Vec<Vec<OcrBox>> {
        let scaled = if scale > 1 {
            image::imageops::resize(
                rgb,
                rgb.width() * scale,
                rgb.height() * scale,
                image::imageops::FilterType::Lanczos3,
            )
        } else {
            rgb.clone()
        };
        let rgba = image::DynamicImage::ImageRgb8(scaled).to_rgba8();
        let sc = scale.max(1) as i32;
        recognize_all_langs_rgba(&rgba)
            .iter()
            .filter_map(|r| extract_boxes(r, sc))
            .collect()
    }

    pub fn prewarm() {
        let _ = get_engines();
    }

    pub fn ocr_boxes_from_gray(gray: &image::GrayImage, scale: i32) -> Vec<Vec<OcrBox>> {
        let rgba = image::DynamicImage::ImageLuma8(gray.clone()).to_rgba8();
        let sc = scale.max(1);
        recognize_all_langs_rgba(&rgba)
            .iter()
            .filter_map(|r| extract_boxes(r, sc))
            .collect()
    }
}

#[cfg(target_os = "windows")]
fn run_windows_ocr(path: &PathBuf) -> Option<String> {
    win_ocr::ocr_file(path)
}

#[cfg(target_os = "windows")]
fn run_windows_ocr_boxes_rgb(rgb: &RgbImage, scale: u32) -> Vec<Vec<OcrBox>> {
    win_ocr::ocr_boxes_from_rgb(rgb, scale)
}

#[cfg(target_os = "windows")]
fn run_windows_ocr_boxes_gray(gray: &GrayImage, scale: i32) -> Vec<Vec<OcrBox>> {
    win_ocr::ocr_boxes_from_gray(gray, scale)
}

#[cfg(target_os = "macos")]
const MACOS_OCR_HELPER_SRC: &str = r#"import Vision
import AppKit
import Foundation

let args = CommandLine.arguments
guard args.count >= 3 else { exit(1) }
let mode = args[1]
let path = args[2]
guard let img = NSImage(contentsOfFile: path),
      let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else { exit(1) }

let req = VNRecognizeTextRequest()
req.recognitionLevel = .accurate
req.usesLanguageCorrection = true
req.recognitionLanguages = ["en-US", "zh-Hans"]
try? VNImageRequestHandler(cgImage: cg, options: [:]).perform([req])

if mode == "text" {
    let lines = (req.results ?? []).compactMap { $0.topCandidates(1).first?.string }
    print(lines.joined(separator: "\n"))
} else if mode == "boxes" {
    let W = args.count >= 4 ? (Double(args[3]) ?? Double(cg.width)) : Double(cg.width)
    let H = args.count >= 5 ? (Double(args[4]) ?? Double(cg.height)) : Double(cg.height)
    for obs in (req.results ?? []) {
        guard let cand = obs.topCandidates(1).first else { continue }
        let s = cand.string
        var idx = s.startIndex
        while idx < s.endIndex {
            while idx < s.endIndex && s[idx].isWhitespace { idx = s.index(after: idx) }
            if idx >= s.endIndex { break }
            var end = idx
            while end < s.endIndex && !s[end].isWhitespace { end = s.index(after: end) }
            if let rect = try? cand.boundingBox(for: idx..<end)?.boundingBox {
                let x = Int(rect.origin.x * W)
                let y = Int((1.0 - rect.origin.y - rect.size.height) * H)
                let w = Int(rect.size.width * W)
                let h = Int(rect.size.height * H)
                print("\(x)\t\(y)\t\(w)\t\(h)\t\(s[idx..<end])")
            }
            idx = end
        }
    }
}
"#;

#[cfg(target_os = "macos")]
fn get_macos_ocr_helper() -> Option<&'static PathBuf> {
    static HELPER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    HELPER
        .get_or_init(|| {
            let mut h: u64 = 14695981039346656037;
            for b in MACOS_OCR_HELPER_SRC.as_bytes() {
                h ^= *b as u64;
                h = h.wrapping_mul(1099511628211);
            }
            let dir = crate::core::config::cache_dir();
            let _ = std::fs::create_dir_all(&dir);
            let bin = dir.join(format!("ocr-helper-{h:016x}"));
            if bin.is_file() {
                return Some(bin);
            }
            let src = std::env::temp_dir()
                .join(format!("hd_ocr_helper_{}.swift", uuid::Uuid::new_v4().simple()));
            let tmp_bin = dir.join(format!("ocr-helper-{h:016x}.{}.tmp", uuid::Uuid::new_v4().simple()));
            if std::fs::write(&src, MACOS_OCR_HELPER_SRC).is_err() {
                return None;
            }
            let ok = Command::new("swiftc")
                .args(["-O"])
                .arg(&src)
                .arg("-o")
                .arg(&tmp_bin)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            let _ = std::fs::remove_file(&src);
            if ok && tmp_bin.is_file() {
                if std::fs::rename(&tmp_bin, &bin).is_ok() {
                    return Some(bin);
                }
                let _ = std::fs::remove_file(&tmp_bin);
            }
            None
        })
        .as_ref()
}

#[cfg(target_os = "macos")]
fn run_macos_ocr(path: &PathBuf) -> Option<String> {
    if let Some(helper) = get_macos_ocr_helper() {
        let out = Command::new(helper).arg("text").arg(path).output().ok()?;
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !txt.is_empty() {
                return Some(txt);
            }
        }
        return None;
    }

    // Fallback to `swift -e` if swiftc is unavailable
    let path_str = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let swift_code = format!(
        "import Vision; import AppKit; \
         guard let img = NSImage(contentsOfFile: \"{path_str}\"), \
               let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else {{ exit(1) }}; \
         let req = VNRecognizeTextRequest(); \
         req.recognitionLevel = .accurate; \
         req.usesLanguageCorrection = true; \
         req.recognitionLanguages = [\"en-US\", \"zh-Hans\"]; \
         try? VNImageRequestHandler(cgImage: cg, options: [:]).perform([req]); \
         let lines = (req.results ?? []).compactMap {{ $0.topCandidates(1).first?.string }}; \
         print(lines.joined(separator: \"\\n\"))"
    );
    let out = Command::new("swift")
        .args(["-e", &swift_code])
        .output()
        .ok()?;
    if out.status.success() {
        let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !txt.is_empty() {
            return Some(txt);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn run_macos_ocr_boxes(png_bytes: &[u8], img_w: u32, img_h: u32, scale: i32) -> Option<Vec<OcrBox>> {
    let tmp = std::env::temp_dir()
        .join(format!("hd_macocr_{}.png", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, png_bytes).ok()?;

    let out = if let Some(helper) = get_macos_ocr_helper() {
        Command::new(helper)
            .args(["boxes"])
            .arg(&tmp)
            .arg(img_w.to_string())
            .arg(img_h.to_string())
            .output()
            .ok()
    } else {
        let path_str = tmp.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        let swift_code = format!(
            "import Vision; import AppKit; \
             guard let img = NSImage(contentsOfFile: \"{path_str}\"), \
                   let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else {{ exit(1) }}; \
             let W = Double({img_w}); let H = Double({img_h}); \
             let req = VNRecognizeTextRequest(); \
             req.recognitionLevel = .accurate; \
             req.usesLanguageCorrection = true; \
             req.recognitionLanguages = [\"en-US\", \"zh-Hans\"]; \
             try? VNImageRequestHandler(cgImage: cg, options: [:]).perform([req]); \
             for obs in (req.results ?? []) {{ \
               guard let cand = obs.topCandidates(1).first else {{ continue }}; \
               let s = cand.string; \
               var idx = s.startIndex; \
               while idx < s.endIndex {{ \
                 while idx < s.endIndex && s[idx].isWhitespace {{ idx = s.index(after: idx) }}; \
                 if idx >= s.endIndex {{ break }}; \
                 var end = idx; \
                 while end < s.endIndex && !s[end].isWhitespace {{ end = s.index(after: end) }}; \
                 if let rect = try? cand.boundingBox(for: idx..<end)?.boundingBox {{ \
                   let x = Int(rect.origin.x * W); \
                   let y = Int((1.0 - rect.origin.y - rect.size.height) * H); \
                   let w = Int(rect.size.width * W); \
                   let h = Int(rect.size.height * H); \
                   print(\"\\(x)\\t\\(y)\\t\\(w)\\t\\(h)\\t\\(s[idx..<end])\") \
                 }}; \
                 idx = end \
               }} \
             }}"
        );
        Command::new("swift").args(["-e", &swift_code]).output().ok()
    };
    let _ = std::fs::remove_file(&tmp);
    let out = out?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut boxes = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let text = clean_word_token(cols[4]);
        if text.is_empty() {
            continue;
        }
        let x: i32 = cols[0].parse().unwrap_or(0);
        let y: i32 = cols[1].parse().unwrap_or(0);
        let w: i32 = cols[2].parse().unwrap_or(0);
        let h: i32 = cols[3].parse().unwrap_or(0);
        if w <= 0 || h <= 0 {
            continue;
        }
        let rw = (w / scale).max(1);
        let rh = (h / scale).max(1);
        if rh > 140 {
            continue;
        }
        boxes.push(OcrBox {
            text: text.to_string(),
            x: x / scale,
            y: y / scale,
            w: rw,
            h: rh,
        });
    }
    if boxes.is_empty() {
        None
    } else {
        Some(boxes)
    }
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

/// Native Win32 fullscreen interactive screenshot overlay (zero external PowerShell / .NET DLLs,
/// ~15ms instant launch, no antivirus lock or fresh-install race, never touches clipboard).
#[cfg(target_os = "windows")]
mod win_snip {
    use image::RgbImage;
    use std::path::PathBuf;
    use std::sync::Once;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, DeleteDC,
        DeleteObject, EndPaint, GetDC, GetDIBits, InvalidateRect, LineTo, MoveToEx, ReleaseDC,
        SelectObject, SetDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
        HDC, PAINTSTRUCT, PS_SOLID, SRCCOPY,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_LWIN,
        VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage,
        RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, TranslateMessage, GWLP_USERDATA, HWND_TOPMOST, IDC_CROSS, MSG,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SWP_SHOWWINDOW, SW_SHOW, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_TIMER, WNDCLASSEXW,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };

    const CLASS_NAME: &[u16] = &[
        b'H' as u16, b'o' as u16, b'v' as u16, b'e' as u16, b'r' as u16, b'D' as u16, b'i' as u16,
        b'c' as u16, b't' as u16, b'S' as u16, b'n' as u16, b'i' as u16, b'p' as u16, 0,
    ];

    struct SnipState {
        vw: i32,
        vh: i32,
        orig_dc: HDC,
        dim_dc: HDC,
        back_dc: HDC,
        dragging: bool,
        start_x: i32,
        start_y: i32,
        cur_x: i32,
        cur_y: i32,
        selected: Option<(i32, i32, i32, i32)>,
    }

    unsafe extern "system" fn snip_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SnipState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let st = &mut *ptr;

        match msg {
            WM_ERASEBKGND => 1,
            WM_KEYDOWN => {
                if wparam == VK_ESCAPE as usize {
                    DestroyWindow(hwnd);
                    return 0;
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_RBUTTONDOWN | WM_TIMER => {
                DestroyWindow(hwnd);
                0
            }
            WM_LBUTTONDOWN => {
                let x = (lparam as u32 & 0xFFFF) as i16 as i32;
                let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                st.dragging = true;
                st.start_x = x;
                st.start_y = y;
                st.cur_x = x;
                st.cur_y = y;
                SetCapture(hwnd);
                InvalidateRect(hwnd, std::ptr::null(), 0);
                0
            }
            WM_MOUSEMOVE => {
                if st.dragging {
                    st.cur_x = (lparam as u32 & 0xFFFF) as i16 as i32;
                    st.cur_y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                0
            }
            WM_LBUTTONUP => {
                if st.dragging {
                    st.dragging = false;
                    ReleaseCapture();
                    let x0 = st.start_x.min(st.cur_x).clamp(0, st.vw);
                    let y0 = st.start_y.min(st.cur_y).clamp(0, st.vh);
                    let x1 = st.start_x.max(st.cur_x).clamp(0, st.vw);
                    let y1 = st.start_y.max(st.cur_y).clamp(0, st.vh);
                    if x1 - x0 >= 8 && y1 - y0 >= 8 {
                        st.selected = Some((x0, y0, x1, y1));
                    }
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                BitBlt(st.back_dc, 0, 0, st.vw, st.vh, st.dim_dc, 0, 0, SRCCOPY);
                if st.dragging {
                    let x0 = st.start_x.min(st.cur_x).clamp(0, st.vw);
                    let y0 = st.start_y.min(st.cur_y).clamp(0, st.vh);
                    let x1 = st.start_x.max(st.cur_x).clamp(0, st.vw);
                    let y1 = st.start_y.max(st.cur_y).clamp(0, st.vh);
                    let w = x1 - x0;
                    let h = y1 - y0;
                    if w > 0 && h > 0 {
                        BitBlt(st.back_dc, x0, y0, w, h, st.orig_dc, x0, y0, SRCCOPY);
                        // Blue selection border (#3B82F6 -> BGR 0x00F6823B)
                        let pen = CreatePen(PS_SOLID, 2, 0x00F6_823B);
                        if !pen.is_null() {
                            let old_pen = SelectObject(st.back_dc, pen as _);
                            MoveToEx(st.back_dc, x0, y0, std::ptr::null_mut());
                            LineTo(st.back_dc, x1, y0);
                            LineTo(st.back_dc, x1, y1);
                            LineTo(st.back_dc, x0, y1);
                            LineTo(st.back_dc, x0, y0);
                            SelectObject(st.back_dc, old_pen);
                            DeleteObject(pen as _);
                        }
                    }
                }
                BitBlt(hdc, 0, 0, st.vw, st.vh, st.back_dc, 0, 0, SRCCOPY);
                EndPaint(hwnd, &ps);
                0
            }
            WM_DESTROY => {
                KillTimer(hwnd, 1);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn wait_modifiers_released() {
        let deadline = Instant::now() + Duration::from_millis(350);
        let mods = [
            VK_CONTROL as i32,
            VK_MENU as i32,
            VK_SHIFT as i32,
            VK_LWIN as i32,
            VK_RWIN as i32,
        ];
        while Instant::now() < deadline {
            let any_down = mods
                .iter()
                .any(|&vk| (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0);
            if !any_down {
                return;
            }
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    pub fn capture_area() -> Option<PathBuf> {
        wait_modifiers_released();

        unsafe {
            static REG: Once = Once::new();
            REG.call_once(|| {
                let mut wc: WNDCLASSEXW = std::mem::zeroed();
                wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
                wc.lpfnWndProc = Some(snip_wnd_proc);
                wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_CROSS);
                wc.lpszClassName = CLASS_NAME.as_ptr();
                RegisterClassExW(&wc);
            });

            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

            let hdc_screen = GetDC(std::ptr::null_mut());
            if hdc_screen.is_null() {
                return None;
            }

            let orig_dc = CreateCompatibleDC(hdc_screen);
            let dim_dc = CreateCompatibleDC(hdc_screen);
            let back_dc = CreateCompatibleDC(hdc_screen);
            let orig_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);
            let dim_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);
            let back_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);

            if orig_dc.is_null()
                || dim_dc.is_null()
                || back_dc.is_null()
                || orig_bmp.is_null()
                || dim_bmp.is_null()
                || back_bmp.is_null()
            {
                if !orig_bmp.is_null() { DeleteObject(orig_bmp as _); }
                if !dim_bmp.is_null() { DeleteObject(dim_bmp as _); }
                if !back_bmp.is_null() { DeleteObject(back_bmp as _); }
                if !orig_dc.is_null() { DeleteDC(orig_dc); }
                if !dim_dc.is_null() { DeleteDC(dim_dc); }
                if !back_dc.is_null() { DeleteDC(back_dc); }
                ReleaseDC(std::ptr::null_mut(), hdc_screen);
                return None;
            }

            let old_orig = SelectObject(orig_dc, orig_bmp as _);
            let old_dim = SelectObject(dim_dc, dim_bmp as _);
            let old_back = SelectObject(back_dc, back_bmp as _);

            BitBlt(orig_dc, 0, 0, vw, vh, hdc_screen, vx, vy, SRCCOPY);

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = vw;
            bmi.bmiHeader.biHeight = -vh; // top-down DIB
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let pixel_bytes = (vw as usize) * (vh as usize) * 4;
            let mut orig_bgra = vec![0u8; pixel_bytes];
            let got = GetDIBits(
                orig_dc,
                orig_bmp,
                0,
                vh as u32,
                orig_bgra.as_mut_ptr() as *mut _,
                &mut bmi,
                DIB_RGB_COLORS,
            );

            let mut dim_bgra = orig_bgra.clone();
            for px in dim_bgra.chunks_exact_mut(4) {
                px[0] = ((px[0] as u16 * 165) >> 8) as u8;
                px[1] = ((px[1] as u16 * 165) >> 8) as u8;
                px[2] = ((px[2] as u16 * 165) >> 8) as u8;
            }
            SetDIBits(
                dim_dc,
                dim_bmp,
                0,
                vh as u32,
                dim_bgra.as_ptr() as *const _,
                &bmi,
                DIB_RGB_COLORS,
            );

            let mut state = SnipState {
                vw,
                vh,
                orig_dc,
                dim_dc,
                back_dc,
                dragging: false,
                start_x: 0,
                start_y: 0,
                cur_x: 0,
                cur_y: 0,
                selected: None,
            };

            if got != 0 {
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    CLASS_NAME.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP | WS_VISIBLE,
                    vx,
                    vy,
                    vw,
                    vh,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                if !hwnd.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut state as *mut SnipState) as isize);
                    ShowWindow(hwnd, SW_SHOW);
                    SetWindowPos(hwnd, HWND_TOPMOST, vx, vy, vw, vh, SWP_SHOWWINDOW);
                    SetForegroundWindow(hwnd);
                    SetFocus(hwnd);
                    SetTimer(hwnd, 1, 60_000, None);
                    InvalidateRect(hwnd, std::ptr::null(), 0);

                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }

            SelectObject(orig_dc, old_orig);
            SelectObject(dim_dc, old_dim);
            SelectObject(back_dc, old_back);
            DeleteObject(orig_bmp as _);
            DeleteObject(dim_bmp as _);
            DeleteObject(back_bmp as _);
            DeleteDC(orig_dc);
            DeleteDC(dim_dc);
            DeleteDC(back_dc);
            ReleaseDC(std::ptr::null_mut(), hdc_screen);

            let (x0, y0, x1, y1) = state.selected?;
            let cw = (x1 - x0) as u32;
            let ch = (y1 - y0) as u32;
            let mut rgb = Vec::with_capacity((cw as usize) * (ch as usize) * 3);
            let stride = (vw as usize) * 4;
            for y in y0..y1 {
                let row = (y as usize) * stride;
                for x in x0..x1 {
                    let off = row + (x as usize) * 4;
                    rgb.push(orig_bgra[off + 2]);
                    rgb.push(orig_bgra[off + 1]);
                    rgb.push(orig_bgra[off]);
                }
            }
            let img = RgbImage::from_raw(cw, ch, rgb)?;
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            img.save(&out).ok()?;
            Some(out)
        }
    }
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
