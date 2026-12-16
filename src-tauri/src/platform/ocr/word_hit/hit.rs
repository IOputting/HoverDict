//! Spatial OCR fragment merging and cursor hit-testing.

use super::vote::HitCandidate;
use super::{clean_word_token, is_cjk, is_strong_hit, refine_word, OcrBox};

/// Merge tightly-touching horizontal Latin/alphanumeric OCR fragments on the same line
/// (e.g. when an engine splits a single word at a low-contrast stroke), without merging
/// distinct space-separated words or CJK phrases.
pub(super) fn merge_tight_fragments(boxes: &[OcrBox]) -> Vec<OcrBox> {
    if boxes.len() <= 1 {
        return boxes.to_vec();
    }
    let mut by_y = boxes.to_vec();
    by_y.sort_by_key(|b| (b.y, b.x));

    // Group boxes into visual rows by vertical overlap so ascender/x-height y differences
    // never split the same line across arbitrary quantization buckets.
    struct Row {
        y_top: i32,
        y_bot: i32,
        items: Vec<OcrBox>,
    }
    let mut rows: Vec<Row> = Vec::new();
    for b in by_y {
        let b_bot = b.y + b.h.max(1);
        let target = rows.iter_mut().find(|r| {
            let y_top = r.y_top.max(b.y);
            let y_bot = r.y_bot.min(b_bot);
            let overlap = (y_bot - y_top).max(0);
            let min_h = (r.y_bot - r.y_top).min(b.h.max(1)).max(1);
            overlap * 2 >= min_h
        });
        if let Some(r) = target {
            r.y_top = r.y_top.min(b.y);
            r.y_bot = r.y_bot.max(b_bot);
            r.items.push(b);
        } else {
            rows.push(Row {
                y_top: b.y,
                y_bot: b_bot,
                items: vec![b],
            });
        }
    }

    let mut merged: Vec<OcrBox> = Vec::with_capacity(boxes.len());
    for mut row in rows {
        row.items.sort_by_key(|b| b.x);
        let row_start = merged.len();
        for b in row.items {
            let can_merge = if merged.len() > row_start {
                let prev = &merged[merged.len() - 1];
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
                // Scale max fragment gap subtly with glyph height so real word spaces never glue,
                // while allowing 2px gaps for lowercase continuation fragments (e.g. "backpo" + "rt").
                let b_starts_lower = b
                    .text
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_lowercase())
                    .unwrap_or(false);
                let max_gap = if b_starts_lower && b.text.chars().count() <= 2 {
                    (min_h / 7).clamp(2, 4)
                } else {
                    (min_h / 10).clamp(1, 3)
                };
                let min_gap = -(min_h / 4).max(2);
                both_latin
                    && has_tiny_frag
                    && overlap * 2 >= min_h
                    && (min_gap..=max_gap).contains(&gap)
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
    }
    merged
}

pub(super) fn hit_test_candidate(
    boxes: &[OcrBox],
    rel_x: i32,
    rel_y: i32,
    tol: i32,
    weight: i32,
) -> Option<HitCandidate> {
    let split = split_mixed_script_boxes(boxes);
    let boxes = merge_tight_fragments(&split);

    let direct: Vec<(&OcrBox, String)> = boxes
        .iter()
        .filter(|b| {
            rel_x >= b.x - tol
                && rel_x <= b.x + b.w + tol
                && rel_y >= b.y - tol
                && rel_y <= b.y + b.h + tol
        })
        .filter_map(|b| {
            let word = clean_word_token(&refine_word(b, rel_x));
            if word.is_empty() {
                None
            } else {
                Some((b, word))
            }
        })
        .collect();
    if let Some((best, mut word)) = direct.into_iter().min_by_key(|(b, w)| {
        let inside = rel_x >= b.x
            && rel_x <= b.x + b.w
            && rel_y >= b.y
            && rel_y <= b.y + b.h;
        // Distance to nearest point on the box (0 when cursor is inside the box).
        // Weight vertical distance 3x higher so we never jump to an adjacent line.
        let edge_dx = (b.x - rel_x).max(0).max(rel_x - (b.x + b.w)) as i64;
        let edge_dy = (b.y - rel_y).max(0).max(rel_y - (b.y + b.h)) as i64;
        let area = (b.w.max(1) as i64) * (b.h.max(1) as i64);
        // When outside the box (within tol), prefer substantial words over 1-char Latin noise.
        let weak_outside = !inside && !is_strong_hit(w);
        (!inside, weak_outside, edge_dy * 3 + edge_dx, area)
    }) {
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
        return Some(HitCandidate {
            word,
            direct: true,
            weight,
            pass_id: 0,
        });
    }

    // Same-line fallback: only accept substantial words (CJK or >=2 Latin letters)
    // so stray single-character OCR noise near the cursor is never returned as a false hit.
    let line_ytol = tol.max(10);
    let line_xtol = (tol * 3).max(28);
    let same_line: Vec<&OcrBox> = boxes
        .iter()
        .filter(|b| rel_y >= b.y - line_ytol && rel_y <= b.y + b.h + line_ytol)
        .collect();
    if let Some(best) = same_line
        .into_iter()
        .min_by_key(|b| (rel_x - b.x).abs().min((rel_x - (b.x + b.w)).abs()))
    {
        let dx = (rel_x - best.x).abs().min((rel_x - (best.x + best.w)).abs());
        if dx <= line_xtol {
            let word = clean_word_token(&refine_word(best, rel_x));
            if is_strong_hit(&word) {
                return Some(HitCandidate {
                    word,
                    direct: false,
                    weight: weight - 5,
                    pass_id: 0,
                });
            }
        }
    }
    None
}

/// Fallback hit-test for when the cursor rests on an icon graphic above its label:
/// finds the closest substantial label directly below rel_x inside the lower strip.
#[cfg(any(target_os = "windows", test))]
pub(super) fn hit_test_below_icon(boxes: &[OcrBox], rel_x: i32, weight: i32) -> Option<HitCandidate> {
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
            pass_id: 0,
        })
    } else {
        None
    }
}

#[cfg(test)]
pub(super) fn hit_test(boxes: &[OcrBox], rel_x: i32, rel_y: i32, tol: i32) -> Option<String> {
    hit_test_candidate(boxes, rel_x, rel_y, tol, 10).map(|c| c.word)
}

