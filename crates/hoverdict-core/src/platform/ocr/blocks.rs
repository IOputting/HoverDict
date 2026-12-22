//! Visual OCR block representation and line-to-paragraph grouping for overlay translation.

use super::text_score::clean_ocr_text;
use super::word_hit::is_cjk;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrBlock {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub line_count: usize,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WordSpan {
    pub text: String,
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub line_id: usize,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn is_circle_like_glyph(s: &str) -> bool {
    let mut chars = s.trim().chars();
    let Some(ch) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    matches!(ch, 'O' | 'o' | '0' | '○' | '〇' | '◎' | '●' | '◯' | '◦' | '°')
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn is_single_axis_label(s: &str) -> bool {
    let mut chars = s.trim().chars();
    let Some(ch) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    ch.is_ascii_alphabetic() || ch.is_ascii_digit()
}

/// Filter dense repeating graphic/circle-array OCR false positives (e.g. Go boards,
/// pinout grids, bubble charts where circles are misread as `O`/`o`/`0`/`○`, grid
/// crosshairs as `十`, and adjacent single-letter axis labels) at the word-box level
/// BEFORE line/paragraph merging.
///
/// Normal text (including multi-character words like `OK`, `CPU`, `USB`, and prose
/// containing standalone `O`/`A`/`I`/`十`) is completely unaffected because suppression
/// requires a dense local neighborhood of `>= 8` similar-height circle-like glyphs.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn filter_dense_graphic_words(spans: Vec<WordSpan>) -> (Vec<WordSpan>, bool) {
    if spans.len() < 8 {
        return (spans, false);
    }

    // Step 1: Collect square-ish circle-like glyph candidates and deduplicate overlapping boxes.
    let mut o_candidates: Vec<(f32, f32, f32)> = Vec::new(); // (cx, cy, h)
    for sp in &spans {
        if !is_circle_like_glyph(&sp.text) {
            continue;
        }
        let w = (sp.x1 - sp.x0).max(1) as f32;
        let h = (sp.y1 - sp.y0).max(1) as f32;
        let aspect = w / h;
        if !(0.55..=1.65).contains(&aspect) {
            continue;
        }
        let cx = (sp.x0 + sp.x1) as f32 * 0.5;
        let cy = (sp.y0 + sp.y1) as f32 * 0.5;
        let dup = o_candidates.iter().any(|&(ex, ey, eh)| {
            let mh = h.min(eh).max(4.0);
            (cx - ex).abs() <= mh * 0.45 && (cy - ey).abs() <= mh * 0.45
        });
        if !dup {
            o_candidates.push((cx, cy, h));
        }
    }

    if o_candidates.len() < 8 {
        return (spans, false);
    }

    // Step 2: Find circle-like seeds that have >= 8 similar-height neighbors within ±4.8*h.
    let mut dense_seeds: Vec<(f32, f32, f32)> = Vec::new();
    for &(cx, cy, h) in &o_candidates {
        let radius = (h * 4.8).max(24.0);
        let h_lo = h * 0.75;
        let h_hi = h * 1.25;
        let neighbors = o_candidates
            .iter()
            .filter(|&&(nx, ny, nh)| {
                nh >= h_lo
                    && nh <= h_hi
                    && (nx - cx).abs() <= radius
                    && (ny - cy).abs() <= radius
            })
            .count();
        if neighbors >= 8 {
            dense_seeds.push((cx, cy, h));
        }
    }

    if dense_seeds.is_empty() {
        return (spans, false);
    }

    // Step 3: Identify single-char spans that belong to a real multi-character baseline word
    // (e.g. "A title" or "I am" beside a diagram) so they are never suppressed as axis labels.
    let multi_char_anchors: Vec<(usize, i32, i32, i32)> = spans
        .iter()
        .filter(|sp| sp.text.trim().chars().count() >= 2)
        .map(|sp| (sp.line_id, sp.x0, sp.x1, (sp.y1 - sp.y0).max(8)))
        .collect();

    let orig_len = spans.len();
    let mut kept = Vec::with_capacity(orig_len);
    for sp in spans {
        let trimmed = sp.text.trim();
        if trimmed.chars().count() >= 2 {
            kept.push(sp);
            continue;
        }
        let h = (sp.y1 - sp.y0).max(1) as f32;
        let cx = (sp.x0 + sp.x1) as f32 * 0.5;
        let cy = (sp.y0 + sp.y1) as f32 * 0.5;

        let attached_to_word = multi_char_anchors.iter().any(|&(lid, ax0, ax1, ah)| {
            if lid != sp.line_id {
                return false;
            }
            let max_gap = ((ah.max(sp.y1 - sp.y0) as f32) * 2.2).round() as i32;
            let gap = if sp.x1 < ax0 {
                ax0 - sp.x1
            } else if sp.x0 > ax1 {
                sp.x0 - ax1
            } else {
                0
            };
            gap <= max_gap
        });
        if attached_to_word {
            kept.push(sp);
            continue;
        }

        let suppress = if is_circle_like_glyph(trimmed) {
            dense_seeds.iter().any(|&(sx, sy, sh)| {
                let rad = (sh * 4.8).max(24.0);
                h >= sh * 0.65
                    && h <= sh * 1.45
                    && (cx - sx).abs() <= rad
                    && (cy - sy).abs() <= rad
            })
        } else if trimmed == "十" {
            dense_seeds.iter().any(|&(sx, sy, sh)| {
                let rad = (sh * 5.5).max(28.0);
                (cx - sx).abs() <= rad && (cy - sy).abs() <= rad
            })
        } else if is_single_axis_label(trimmed) {
            dense_seeds.iter().any(|&(sx, sy, sh)| {
                let rad = (sh * 3.5).max(20.0);
                h >= sh * 0.50
                    && h <= sh * 1.60
                    && (cx - sx).abs() <= rad
                    && (cy - sy).abs() <= rad
            })
        } else {
            false
        };

        if !suppress {
            kept.push(sp);
        }
    }

    let filtered_any = kept.len() < orig_len;
    (kept, filtered_any)
}

/// Split word spans within each OCR line across wide horizontal gaps (multi-column / buttons)
/// to produce visual line-level `OcrBlock`s.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn build_line_blocks_from_spans(mut spans: Vec<WordSpan>) -> Vec<OcrBlock> {
    if spans.is_empty() {
        return Vec::new();
    }
    spans.sort_by_key(|s| (s.line_id, s.x0));

    let mut out = Vec::new();
    let mut i = 0;
    while i < spans.len() {
        let lid = spans[i].line_id;
        let mut j = i + 1;
        while j < spans.len() && spans[j].line_id == lid {
            j += 1;
        }

        let mut cur_words: Vec<String> = Vec::new();
        let mut bx0 = 0i32;
        let mut by0 = 0i32;
        let mut bx1 = 0i32;
        let mut by1 = 0i32;

        for sp in &spans[i..j] {
            if cur_words.is_empty() {
                bx0 = sp.x0;
                by0 = sp.y0;
                bx1 = sp.x1;
                by1 = sp.y1;
                cur_words.push(sp.text.clone());
                continue;
            }
            let cur_h = (by1 - by0).max(sp.y1 - sp.y0).max(12);
            let gap_x = sp.x0 - bx1;
            let split_thresh = ((cur_h as f32) * 2.6).round() as i32;
            if gap_x > split_thresh.max(40) {
                out.push(OcrBlock {
                    text: cur_words.join(" "),
                    x: bx0,
                    y: by0,
                    w: (bx1 - bx0).max(1),
                    h: (by1 - by0).max(1),
                    line_count: 1,
                });
                cur_words.clear();
                bx0 = sp.x0;
                by0 = sp.y0;
                bx1 = sp.x1;
                by1 = sp.y1;
                cur_words.push(sp.text.clone());
            } else {
                bx0 = bx0.min(sp.x0);
                by0 = by0.min(sp.y0);
                bx1 = bx1.max(sp.x1);
                by1 = by1.max(sp.y1);
                cur_words.push(sp.text.clone());
            }
        }
        if !cur_words.is_empty() {
            out.push(OcrBlock {
                text: cur_words.join(" "),
                x: bx0,
                y: by0,
                w: (bx1 - bx0).max(1),
                h: (by1 - by0).max(1),
                line_count: 1,
            });
        }
        i = j;
    }
    out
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
pub(super) fn group_lines_into_blocks(mut lines: Vec<OcrBlock>) -> Vec<OcrBlock> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_circle_grid_filtered_without_harming_adjacent_labels() {
        let mut spans = Vec::new();
        // 4x4 dense circle array misread as O/o/0/○ (20x20 boxes spaced 36px apart)
        let glyphs = ["O", "o", "0", "○"];
        for r in 0..4usize {
            for c in 0..4usize {
                let x0 = 100 + (c as i32) * 36;
                let y0 = 100 + (r as i32) * 36;
                spans.push(WordSpan {
                    text: glyphs[(r + c) % glyphs.len()].to_string(),
                    x0,
                    y0,
                    x1: x0 + 20,
                    y1: y0 + 20,
                    line_id: r,
                });
            }
        }
        // Adjacent single-letter axis labels & crosshair "十"
        spans.push(WordSpan {
            text: "A".into(),
            x0: 100,
            y0: 70,
            x1: 116,
            y1: 88,
            line_id: 10,
        });
        spans.push(WordSpan {
            text: "十".into(),
            x0: 136,
            y0: 136,
            x1: 156,
            y1: 156,
            line_id: 11,
        });
        // Real text labels beside the diagram must be 100% preserved
        spans.push(WordSpan {
            text: "OK".into(),
            x0: 260,
            y0: 100,
            x1: 290,
            y1: 120,
            line_id: 20,
        });
        spans.push(WordSpan {
            text: "CPU".into(),
            x0: 260,
            y0: 130,
            x1: 300,
            y1: 150,
            line_id: 21,
        });
        spans.push(WordSpan {
            text: "USB".into(),
            x0: 260,
            y0: 160,
            x1: 300,
            y1: 180,
            line_id: 22,
        });
        // Single-letter "A" attached to multi-char word "Title" on same line must survive
        spans.push(WordSpan {
            text: "A".into(),
            x0: 100,
            y0: 40,
            x1: 114,
            y1: 60,
            line_id: 30,
        });
        spans.push(WordSpan {
            text: "Title".into(),
            x0: 120,
            y0: 40,
            x1: 170,
            y1: 60,
            line_id: 30,
        });

        let (kept, filtered_any) = filter_dense_graphic_words(spans);
        assert!(filtered_any);
        let texts: Vec<&str> = kept.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["OK", "CPU", "USB", "A", "Title"]);
    }

    #[test]
    fn pure_circle_grid_returns_filtered_empty() {
        let mut spans = Vec::new();
        for r in 0..3 {
            for c in 0..3 {
                let x0 = 50 + c * 32;
                let y0 = 50 + r * 32;
                spans.push(WordSpan {
                    text: "O".into(),
                    x0,
                    y0,
                    x1: x0 + 20,
                    y1: y0 + 20,
                    line_id: r as usize,
                });
            }
        }
        let (kept, filtered_any) = filter_dense_graphic_words(spans);
        assert!(filtered_any);
        assert!(kept.is_empty());
    }

    #[test]
    fn normal_prose_with_standalone_o_and_ten_untouched() {
        let spans = vec![
            WordSpan { text: "O".into(), x0: 10, y0: 10, x1: 24, y1: 28, line_id: 0 },
            WordSpan { text: "my".into(), x0: 30, y0: 10, x1: 58, y1: 28, line_id: 0 },
            WordSpan { text: "十".into(), x0: 70, y0: 10, x1: 88, y1: 28, line_id: 0 },
            WordSpan { text: "A".into(), x0: 10, y0: 40, x1: 24, y1: 58, line_id: 1 },
        ];
        let (kept, filtered_any) = filter_dense_graphic_words(spans);
        assert!(!filtered_any);
        assert_eq!(kept.len(), 4);
    }
}
