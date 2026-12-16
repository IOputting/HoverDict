//! Visual OCR block representation and line-to-paragraph grouping for overlay translation.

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

fn starts_with_list_marker(s: &str) -> bool {
    let t = s.trim_start();
    let mut chars = t.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if matches!(
        first,
        'â€¢' | 'Â·' | 'â–ª' | 'â–«' | 'â–¸' | 'â–º' | 'â—¦' | 'â—‹' | 'â—' | 'â˜' | 'â˜‘' | 'âœ“' | 'âœ”' | 'âœ—' | 'âœ˜'
    ) {
        return true;
    }
    if matches!(first, '-' | '*' | '+') && chars.next().map(|c| c == ' ').unwrap_or(false) {
        return true;
    }
    // Numbered or lettered option prefix like "1. ", "2) ", "(1) ", "A. ", "B) "
    if first.is_ascii_digit() {
        let rest = t.trim_start_matches(|c: char| c.is_ascii_digit());
        if rest.starts_with(". ") || rest.starts_with(") ") || rest.starts_with("ã€") {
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
                        .ends_with(['.', '!', '?', 'ã€‚', 'ï¼', 'ï¼Ÿ'])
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
                                'ï¼Œ' | 'ã€‚' | 'ï¼' | 'ï¼Ÿ' | 'ï¼›' | 'ï¼š' | 'ã€' | 'ï¼ˆ' | 'ï¼‰' | 'ã€Š'
                                    | 'ã€‹' | 'ã€Œ' | 'ã€' | 'ã€Ž' | 'ã€' | 'ã€' | 'ã€‘' | 'â€œ' | 'â€'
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
