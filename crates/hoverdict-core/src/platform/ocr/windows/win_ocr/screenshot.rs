//! Adaptive scaling and single-pass CJK radical-split retry for Windows.Media.Ocr.

use image::{imageops, RgbImage};

use super::super::super::preprocess::estimate_median_line_height;
use super::super::super::text_score::is_han;
use super::super::super::OcrBlock;
use super::boxes::recognize_tile_lines;

/// Return true when estimated horizontal text height is small (< 18 px) or cannot be
/// reliably estimated, preserving the original 2x upscaling fallback for sparse/textured crops.
pub(super) fn needs_2x_upscale(img: &RgbImage) -> bool {
    estimate_median_line_height(img).is_none_or(|h| h < 18)
}

fn is_suspicious_pair(a: char, b: char) -> bool {
    (is_han(a) && "刂阝攵彡".contains(b)) || ("亻扌氵忄犭纟讠钅".contains(a) && is_han(b))
}

fn suspicious(s: &str) -> bool {
    let mut prev: Option<char> = None;
    for c in s.chars().filter(|c| !matches!(c, ' ' | '\u{a0}' | '\u{3000}')) {
        if prev.is_some_and(|a| is_suspicious_pair(a, c)) {
            return true;
        }
        prev = Some(c);
    }
    false
}

fn same_region(a: &OcrBlock, b: &OcrBlock) -> bool {
    let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    let area = i64::from(w.max(0)) * i64::from(h.max(0));
    let union = i64::from(a.w.max(0)) * i64::from(a.h.max(0))
        + i64::from(b.w.max(0)) * i64::from(b.h.max(0))
        - area;
    area > 0 && area * 2 >= union
}

/// Accept only local two-to-one radical merges with identical surrounding characters.
fn safer(old: &str, new: &str) -> bool {
    let compact = |s: &str| {
        s.chars()
            .filter(|c| !matches!(c, ' ' | '\u{a0}' | '\u{3000}'))
            .collect::<Vec<_>>()
    };
    let (a, b) = (compact(old), compact(new));
    if b.len() < 3 || b.len() >= a.len() || suspicious(new) {
        return false;
    }
    let mut i = 0;
    for c in b {
        if i + 1 < a.len() && is_han(c) && is_suspicious_pair(a[i], a[i + 1]) {
            i += 2;
        } else if a.get(i) == Some(&c) {
            i += 1;
        } else {
            return false;
        }
    }
    i == a.len()
}

fn retry_once<F>(lines: &mut [OcrBlock], retry: F)
where
    F: FnOnce() -> Vec<OcrBlock>,
{
    if !lines.iter().any(|b| suspicious(&b.text)) {
        return;
    }
    let alternatives = retry();
    for line in lines.iter_mut().filter(|b| suspicious(&b.text)) {
        let mut matches = alternatives.iter().filter(|b| same_region(line, b));
        let (Some(other), None) = (matches.next(), matches.next()) else {
            continue;
        };
        if safer(&line.text, &other.text) {
            line.text.clone_from(&other.text);
        }
    }
}

pub(super) fn recognize_lines_adaptive(rgb: &RgbImage, can_double: bool) -> (Vec<OcrBlock>, bool) {
    let (w, h) = rgb.dimensions();
    let doubled = can_double && needs_2x_upscale(rgb);
    let at_size = |rw: u32, rh: u32| {
        if (rw, rh) == (w, h) {
            return recognize_tile_lines(rgb, 0, 0, 1.0, 1.0);
        }
        let scaled = imageops::resize(rgb, rw, rh, imageops::FilterType::Lanczos3);
        recognize_tile_lines(&scaled, 0, 0, rw as f32 / w as f32, rh as f32 / h as f32)
    };
    let (mut lines, filtered) = if doubled {
        at_size(w * 2, h * 2)
    } else {
        at_size(w, h)
    };
    if !filtered && w >= 16 && h >= 16 {
        let height = lines
            .iter()
            .filter(|b| suspicious(&b.text))
            .map(|b| b.h)
            .max()
            .unwrap_or(0);
        retry_once(&mut lines, || {
            if doubled {
                at_size(w, h).0
            } else if height >= 48 {
                let k = (28.0 / height as f32).clamp(0.35, 0.75);
                let rw = ((w as f32 * k).round() as u32).max(1);
                let rh = ((h as f32 * k).round() as u32).max(1);
                at_size(rw, rh).0
            } else {
                at_size((w * 3 / 4).max(1), (h * 3 / 4).max(1)).0
            }
        });
    }
    (lines, filtered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(s: &str) -> OcrBlock {
        OcrBlock {
            text: s.into(),
            x: 1,
            y: 2,
            w: 200,
            h: 32,
            line_count: 1,
        }
    }

    #[test]
    fn skip_normal() {
        retry_once(&mut [line("识别测试")], || panic!("unexpected retry"));
        retry_once(&mut [], || panic!("empty retry"));
    }

    #[test]
    fn one_pass() {
        let mut rows = [line("中文识另 刂测试"), line("原始正常行")];
        let mut n = 0;
        retry_once(&mut rows, || {
            n += 1;
            vec![line("中文识别测试")]
        });
        assert_eq!(n, 1);
        assert_eq!(rows[0].text, "中文识别测试");
        assert_eq!(rows[1].text, "原始正常行");
        assert!(safer("费用支亻寸", "费用支付"));
    }

    #[test]
    fn reject_ambiguous() {
        let bad = "识另刂测试";
        let mut far = line("识别测试");
        far.x = 150;
        for v in [
            vec![],
            vec![far],
            vec![line("识别测试"), line("识别测试")],
            vec![line("识别")],
            vec![line("另刂测试")],
            vec![line("识别错字")],
        ] {
            let mut rows = [line(bad)];
            retry_once(&mut rows, || v);
            assert_eq!(rows[0].text, bad);
        }
    }
}
