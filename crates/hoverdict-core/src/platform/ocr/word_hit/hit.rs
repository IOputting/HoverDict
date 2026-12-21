//! Spatial OCR fragment merging and cursor hit-testing.

use super::cjk_seg::segment_cjk_spans;
use super::vote::{HitCandidate, HitTier};
use super::{
    clean_word_token, is_cjk, is_cjk_period_misread, is_punct_only, is_strong_hit, refine_word,
    split_mixed_script_boxes, OcrBox,
};

fn is_common_short_en_word(s: &str) -> bool {
    if s.len() != 2 || !s.is_ascii() {
        return false;
    }
    matches!(
        s.to_ascii_lowercase().as_str(),
        "to" | "in"
            | "of"
            | "on"
            | "at"
            | "by"
            | "is"
            | "it"
            | "as"
            | "or"
            | "an"
            | "be"
            | "do"
            | "go"
            | "no"
            | "so"
            | "up"
            | "we"
            | "he"
            | "my"
            | "if"
            | "am"
            | "me"
            | "us"
    )
}

fn same_visual_row(a: &OcrBox, b: &OcrBox) -> bool {
    let y_top = a.y.max(b.y);
    let y_bot = (a.y + a.h).min(b.y + b.h);
    (y_bot - y_top) * 2 >= a.h.min(b.h).max(1)
}

fn horiz_gap(a: &OcrBox, b: &OcrBox) -> i32 {
    if b.x >= a.x + a.w {
        b.x - (a.x + a.w)
    } else if a.x >= b.x + b.w {
        a.x - (b.x + b.w)
    } else {
        0
    }
}

fn is_adjacent_to_cjk(target: &OcrBox, boxes: &[OcrBox]) -> bool {
    let max_gap = (target.h * 2).max(24);
    boxes.iter().any(|o| {
        !std::ptr::eq(o, target)
            && same_visual_row(target, o)
            && horiz_gap(target, o) <= max_gap
            && o.text.chars().any(is_cjk)
    })
}

fn is_adjacent_to_latin(target: &OcrBox, boxes: &[OcrBox]) -> bool {
    let max_gap = (target.h * 2).max(24);
    boxes.iter().any(|o| {
        !std::ptr::eq(o, target)
            && same_visual_row(target, o)
            && horiz_gap(target, o) <= max_gap
            && o.text.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2
    })
}

fn is_cjk_punct_box(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty()
        && t.chars().all(|c| {
            matches!(
                c,
                '，' | '。'
                    | '、'
                    | '；'
                    | '：'
                    | '！'
                    | '？'
                    | '「'
                    | '」'
                    | '『'
                    | '』'
                    | '【'
                    | '】'
                    | '（'
                    | '）'
                    | '《'
                    | '》'
                    | '〈'
                    | '〉'
                    | '…'
                    | '—'
                    | '～'
                    | '·'
                    | '．'
            )
        })
}

fn is_boundary_box(b: &OcrBox, boxes: &[OcrBox]) -> bool {
    is_punct_only(&b.text) || (is_cjk_period_misread(&b.text) && is_adjacent_to_cjk(b, boxes))
}

/// Merge tightly-touching horizontal Latin/alphanumeric OCR fragments on the same line
/// (e.g. when an engine splits a single word at a low-contrast stroke), without merging
/// distinct space-separated words or CJK phrases.
pub fn merge_tight_fragments(boxes: &[OcrBox]) -> Vec<OcrBox> {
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
                // Avoid gluing a complete word with a following common short word
                // (e.g. "backport" + "to" at gap=2), while still repairing split tails
                // like "backpo" + "rt" or "Interne" + "t".
                let looks_like_separate_short_word = prev.text.chars().count() >= 4
                    && gap >= 2
                    && is_common_short_en_word(&b.text);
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
                    && !looks_like_separate_short_word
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

/// Group contiguous same-row CJK boxes around `best` (breaking on punctuation,
/// CJK-adjacent period misreads, Latin boxes, or wide gaps), segment the full CJK run
/// into lexical words, and return the word + x_range under `rel_x`.
fn extract_cjk_line_word(boxes: &[OcrBox], best: &OcrBox, rel_x: i32) -> (String, (i32, i32)) {
    let mut row: Vec<&OcrBox> = boxes
        .iter()
        .filter(|o| same_visual_row(best, o))
        .collect();
    row.sort_by_key(|o| o.x);

    let Some(best_idx) = row.iter().position(|o| std::ptr::eq(*o, best)) else {
        return (
            clean_word_token(&refine_word(best, rel_x)),
            (best.x, best.x + best.w),
        );
    };

    let row_h = best.h.max(12);
    let max_gap = ((row_h as f32) * 0.75).round().max(10.0) as i32;
    let is_pure_cjk_box = |o: &OcrBox| {
        !is_boundary_box(o, boxes) && !o.text.is_empty() && o.text.chars().all(is_cjk)
    };

    let mut left_idx = best_idx;
    while left_idx > 0 {
        let prev = row[left_idx - 1];
        let cur = row[left_idx];
        let gap = cur.x - (prev.x + prev.w);
        if is_pure_cjk_box(prev) && gap <= max_gap {
            left_idx -= 1;
        } else {
            break;
        }
    }
    let mut right_idx = best_idx;
    while right_idx + 1 < row.len() {
        let cur = row[right_idx];
        let next = row[right_idx + 1];
        let gap = next.x - (cur.x + cur.w);
        if is_pure_cjk_box(next) && gap <= max_gap {
            right_idx += 1;
        } else {
            break;
        }
    }

    let mut line_chars: Vec<char> = Vec::new();
    let mut char_spans: Vec<(i32, i32)> = Vec::new();
    for b in &row[left_idx..=right_idx] {
        let cs: Vec<char> = b.text.chars().filter(|&c| is_cjk(c)).collect();
        let n = cs.len();
        if n == 0 {
            continue;
        }
        let w = b.w.max(1) as f32;
        for (i, ch) in cs.into_iter().enumerate() {
            let x0 = b.x + ((i as f32 / n as f32) * w).floor() as i32;
            let x1 = b.x + (((i + 1) as f32 / n as f32) * w).ceil() as i32;
            line_chars.push(ch);
            char_spans.push((x0, x1.max(x0 + 1)));
        }
    }

    if line_chars.is_empty() {
        return (
            clean_word_token(&refine_word(best, rel_x)),
            (best.x, best.x + best.w),
        );
    }

    let anchor_idx = char_spans
        .iter()
        .enumerate()
        .min_by_key(|(_, &(x0, x1))| {
            if rel_x >= x0 && rel_x <= x1 {
                0
            } else {
                (x0 - rel_x).max(0).max(rel_x - x1)
            }
        })
        .map(|(i, _)| i)
        .unwrap_or(0);

    let line_text: String = line_chars.iter().collect();
    let spans = segment_cjk_spans(&line_text);
    for (s, e) in spans {
        if anchor_idx >= s && anchor_idx < e && e <= line_chars.len() {
            let word: String = line_chars[s..e].iter().collect();
            let x0 = char_spans[s].0;
            let x1 = char_spans[e - 1].1;
            return (word, (x0, x1));
        }
    }

    let ch = line_chars[anchor_idx].to_string();
    (ch, char_spans[anchor_idx])
}

pub fn hit_test_candidate(
    boxes: &[OcrBox],
    rel_x: i32,
    rel_y: i32,
    tol: i32,
    weight: i32,
) -> Option<HitCandidate> {
    let split = split_mixed_script_boxes(boxes);
    let boxes = merge_tight_fragments(&split);

    // If cursor is strictly inside a CJK punctuation box or a CJK-adjacent period misread
    // (e.g. "。" misread as "o"/"O"/"0"), return None immediately so we neither pop up a
    // bogus "o" card nor jump across punctuation to an unrelated neighbor word.
    let inside_cjk_boundary = boxes.iter().any(|b| {
        rel_x >= b.x
            && rel_x <= b.x + b.w
            && rel_y >= b.y
            && rel_y <= b.y + b.h
            && (is_cjk_punct_box(&b.text)
                || (is_cjk_period_misread(&b.text) && is_adjacent_to_cjk(b, &boxes)))
    });
    if inside_cjk_boundary {
        return None;
    }

    let direct: Vec<(&OcrBox, String)> = boxes
        .iter()
        .filter(|b| !is_boundary_box(b, &boxes))
        .filter(|b| {
            rel_x >= b.x - tol
                && rel_x <= b.x + b.w + tol
                && rel_y >= b.y - tol
                && rel_y <= b.y + b.h + tol
        })
        .filter_map(|b| {
            let word = clean_word_token(&refine_word(b, rel_x));
            if word.is_empty() {
                return None;
            }
            // Reject stray 1-char ASCII OCR noise (e.g. "o", "0", "e", "1") even on direct hit;
            // allow genuine 1-letter English words ("a", "I") only when adjacent to English text.
            if !is_strong_hit(&word) {
                let allowed_article =
                    matches!(word.as_str(), "a" | "A" | "I") && is_adjacent_to_latin(b, &boxes);
                if !allowed_article {
                    return None;
                }
            }
            Some((b, word))
        })
        .collect();

    if let Some((best, word)) = direct.into_iter().min_by_key(|(b, w)| {
        let inside = rel_x >= b.x
            && rel_x <= b.x + b.w
            && rel_y >= b.y
            && rel_y <= b.y + b.h;
        // Distance to nearest point on the box (0 when cursor is inside the box).
        // Weight vertical distance 3x higher so we never jump to an adjacent line.
        let edge_dx = (b.x - rel_x).max(0).max(rel_x - (b.x + b.w)) as i64;
        let edge_dy = (b.y - rel_y).max(0).max(rel_y - (b.y + b.h)) as i64;
        let area = (b.w.max(1) as i64) * (b.h.max(1) as i64);
        let weak_outside = !inside && !is_strong_hit(w);
        (!inside, weak_outside, edge_dy * 3 + edge_dx, area)
    }) {
        let inside = rel_x >= best.x
            && rel_x <= best.x + best.w
            && rel_y >= best.y
            && rel_y <= best.y + best.h;
        let tier = if inside { HitTier::Inside } else { HitTier::Near };

        if best.text.chars().any(is_cjk) {
            let (seg_word, x_range) = extract_cjk_line_word(&boxes, best, rel_x);
            if !seg_word.is_empty() {
                return Some(HitCandidate {
                    word: seg_word,
                    direct: true,
                    tier,
                    x_range: Some(x_range),
                    weight,
                    pass_id: 0,
                });
            }
        }

        return Some(HitCandidate {
            word,
            direct: true,
            tier,
            x_range: Some((best.x, best.x + best.w)),
            weight,
            pass_id: 0,
        });
    }

    // Same-line fallback: tight vertical & horizontal bands so blank whitespace between
    // lines or between words returns None instead of jumping to a distant word.
    let line_ytol = tol.min(6);
    let line_xtol = (tol * 2).min(18);
    let same_line: Vec<&OcrBox> = boxes
        .iter()
        .filter(|b| !is_boundary_box(b, &boxes))
        .filter(|b| rel_y >= b.y - line_ytol && rel_y <= b.y + b.h + line_ytol)
        .collect();
    if let Some(best) = same_line
        .into_iter()
        .min_by_key(|b| (b.x - rel_x).max(0).max(rel_x - (b.x + b.w)))
    {
        let dx = (best.x - rel_x).max(0).max(rel_x - (best.x + best.w));
        if dx <= line_xtol {
            let (word, x_range) = if best.text.chars().any(is_cjk) {
                extract_cjk_line_word(&boxes, best, rel_x)
            } else {
                (
                    clean_word_token(&refine_word(best, rel_x)),
                    (best.x, best.x + best.w),
                )
            };
            if is_strong_hit(&word) {
                return Some(HitCandidate {
                    word,
                    direct: false,
                    tier: HitTier::SameLine,
                    x_range: Some(x_range),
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
pub fn hit_test_below_icon(boxes: &[OcrBox], rel_x: i32, weight: i32) -> Option<HitCandidate> {
    let boxes = merge_tight_fragments(boxes);
    let best = boxes
        .iter()
        .filter(|b| !is_punct_only(&b.text))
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
            tier: HitTier::SameLine,
            x_range: Some((best.x, best.x + best.w)),
            weight,
            pass_id: 0,
        })
    } else {
        None
    }
}

#[cfg(test)]
pub fn hit_test(boxes: &[OcrBox], rel_x: i32, rel_y: i32, tol: i32) -> Option<String> {
    hit_test_candidate(boxes, rel_x, rel_y, tol, 10).map(|c| c.word)
}
