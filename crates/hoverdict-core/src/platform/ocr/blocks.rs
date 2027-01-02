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
    /// Average height (in source image pixels) of the member OCR lines before grouping.
    /// Zero means "unspecified" (callers fall back to `h / line_count`).
    pub avg_line_h: i32,
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WordSpan {
    pub text: String,
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub line_id: usize,
}

#[cfg(any(target_os = "windows", test))]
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

#[cfg(any(target_os = "windows", test))]
fn is_circle_array_run(s: &str) -> bool {
    let t = s.trim();
    let total = t.chars().count();
    if total < 6 {
        return false;
    }
    let circle_cnt = t
        .chars()
        .filter(|&ch| matches!(ch, 'O' | 'o' | '0' | '○' | '〇' | '◎' | '●' | '◯' | '◦'))
        .count();
    circle_cnt * 100 >= total * 85
}

#[cfg(any(target_os = "windows", test))]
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
#[cfg(any(target_os = "windows", test))]
pub(super) fn filter_dense_graphic_words(spans: Vec<WordSpan>) -> (Vec<WordSpan>, bool) {
    if spans.len() < 3 {
        return (spans, false);
    }

    // Step 0: Detect stacked multi-character circle-array runs (e.g. 12x12 BGA ball grids
    // where WinRT 2x reads each row as "000000000000" or "oooooooooooo").
    let run_indices: Vec<usize> = spans
        .iter()
        .enumerate()
        .filter(|(_, sp)| is_circle_array_run(&sp.text))
        .map(|(idx, _)| idx)
        .collect();
    let mut stacked_run_mask = vec![false; spans.len()];
    if run_indices.len() >= 3 {
        for &i in &run_indices {
            let a = &spans[i];
            let aw = (a.x1 - a.x0).max(1) as f32;
            let ah = (a.y1 - a.y0).max(1) as f32;
            let acy = (a.y0 + a.y1) as f32 * 0.5;
            let aligned_rows = run_indices
                .iter()
                .filter(|&&j| {
                    let b = &spans[j];
                    let bw = (b.x1 - b.x0).max(1) as f32;
                    let bcy = (b.y0 + b.y1) as f32 * 0.5;
                    let min_w = aw.min(bw).max(1.0);
                    let max_w = aw.max(bw);
                    let x_ov = (a.x1.min(b.x1) - a.x0.max(b.x0)) as f32;
                    max_w <= min_w * 1.45
                        && x_ov >= min_w * 0.55
                        && (bcy - acy).abs() <= (ah * 16.0).max(180.0)
                })
                .count();
            if aligned_rows >= 3 {
                stacked_run_mask[i] = true;
            }
        }
    }
    let has_stacked_runs = stacked_run_mask.iter().any(|&m| m);

    // Step 1: Collect square-ish single-character circle-like glyph candidates and deduplicate overlapping boxes.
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

    // Step 2: Find single-char circle-like seeds that have >= 8 similar-height neighbors within ±4.8*h.
    let mut dense_seeds: Vec<(f32, f32, f32)> = Vec::new();
    if o_candidates.len() >= 8 {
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
    }

    if dense_seeds.is_empty() && !has_stacked_runs {
        return (spans, false);
    }

    // Compute stacked-run bounding boxes so stray single-char O/十/axis glyphs inside
    // a verified BGA/pinout array are also suppressed without harming external labels.
    let stacked_boxes: Vec<(i32, i32, i32, i32, i32)> = spans
        .iter()
        .enumerate()
        .filter(|(idx, _)| stacked_run_mask[*idx])
        .map(|(_, sp)| (sp.x0, sp.y0, sp.x1, sp.y1, (sp.y1 - sp.y0).max(8)))
        .collect();

    // Step 3: Identify single-char spans that belong to a real multi-character baseline word
    // (e.g. "A title" or "I am" beside a diagram) so they are never suppressed as axis labels.
    let multi_char_anchors: Vec<(usize, i32, i32, i32)> = spans
        .iter()
        .enumerate()
        .filter(|(idx, sp)| !stacked_run_mask[*idx] && sp.text.trim().chars().count() >= 2)
        .map(|(_, sp)| (sp.line_id, sp.x0, sp.x1, (sp.y1 - sp.y0).max(8)))
        .collect();

    let orig_len = spans.len();
    let mut kept = Vec::with_capacity(orig_len);
    for (idx, sp) in spans.into_iter().enumerate() {
        if stacked_run_mask[idx] {
            continue;
        }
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

        let near_stacked = stacked_boxes.iter().any(|&(sx0, sy0, sx1, sy1, sh)| {
            let pad = (sh * 2).max(16);
            sp.x0 >= sx0 - pad && sp.x1 <= sx1 + pad && sp.y0 >= sy0 - pad && sp.y1 <= sy1 + pad
        });

        let suppress = if is_circle_like_glyph(trimmed) {
            near_stacked
                || dense_seeds.iter().any(|&(sx, sy, sh)| {
                    let rad = (sh * 4.8).max(24.0);
                    h >= sh * 0.65
                        && h <= sh * 1.45
                        && (cx - sx).abs() <= rad
                        && (cy - sy).abs() <= rad
                })
        } else if trimmed == "十" {
            near_stacked
                || dense_seeds.iter().any(|&(sx, sy, sh)| {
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
#[cfg(any(target_os = "windows", test))]
pub(super) fn build_line_blocks_from_spans(mut spans: Vec<WordSpan>) -> Vec<OcrBlock> {
    if spans.is_empty() {
        return Vec::new();
    }
    spans.sort_by_key(|s| (s.line_id, s.x0));

    // Pre-scan for leading UI icon/radio/checkbox glyphs (e.g. `@` / `O` + 21px gap + text)
    // that OCR placed on the same `line_id`. Split a leading glyph when:
    //   (a) >= 2 lines share an aligned leading icon glyph with a clear gap, OR
    //   (b) another nearby line starts left-aligned with `spans[i+1].x0` (task row text column).
    // Prose like `"O my"` has normal word spacing and aligns with `first.x0`, never triggering.
    let mut line_heads: Vec<(usize, i32, i32, i32)> = Vec::new(); // (lid, x0, y0, h)
    let mut leading_radio_lines: Vec<(usize, i32, i32, i32, i32)> = Vec::new(); // (lid, first_x0, second_x0, y0, h)
    {
        let mut i = 0;
        while i < spans.len() {
            let lid = spans[i].line_id;
            let mut j = i + 1;
            while j < spans.len() && spans[j].line_id == lid {
                j += 1;
            }
            let first = &spans[i];
            let fh = (first.y1 - first.y0).max(12);
            line_heads.push((lid, first.x0, first.y0, fh));
            if j - i >= 2 && is_standalone_ui_icon_glyph(&first.text) {
                let second = &spans[i + 1];
                let h = fh.max(second.y1 - second.y0).max(12);
                let fw = (first.x1 - first.x0).max(1);
                let gap_x = second.x0 - first.x1;
                let min_marker_gap = ((h as f32) * 0.65).round().max(10.0) as i32;
                if gap_x >= min_marker_gap && fw * 100 <= h * 165 {
                    leading_radio_lines.push((lid, first.x0, second.x0, first.y0, h));
                }
            }
            i = j;
        }
    }
    let confirmed_leading_radio_lids: std::collections::HashSet<usize> = leading_radio_lines
        .iter()
        .filter(|&&(lid, x0, second_x0, y0, h)| {
            let x_tol = h.max(12);
            let col_tol = (h / 2).max(8);
            let max_dy = (h * 12).max(160);
            let peer_icon = leading_radio_lines.iter().any(|&(olid, ox0, _, oy0, _)| {
                olid != lid && (x0 - ox0).abs() <= x_tol && (y0 - oy0).abs() <= max_dy
            });
            let aligned_text_col = line_heads.iter().any(|&(olid, head_x0, oy0, oh)| {
                olid != lid
                    && (head_x0 - second_x0).abs() <= col_tol
                    && (y0 - oy0).abs() <= max_dy
                    && oh * 100 >= h * 75
                    && oh * 100 <= h * 135
            });
            peer_icon || aligned_text_col
        })
        .map(|&(lid, _, _, _, _)| lid)
        .collect();

    let mut out = Vec::new();
    let mut i = 0;
    while i < spans.len() {
        let lid = spans[i].line_id;
        let mut j = i + 1;
        while j < spans.len() && spans[j].line_id == lid {
            j += 1;
        }

        let line_start = if confirmed_leading_radio_lids.contains(&lid) && j - i >= 2 {
            let sp = &spans[i];
            out.push(OcrBlock {
                text: sp.text.clone(),
                x: sp.x0,
                y: sp.y0,
                w: (sp.x1 - sp.x0).max(1),
                h: (sp.y1 - sp.y0).max(1),
                line_count: 1,
                avg_line_h: (sp.y1 - sp.y0).max(1),
            });
            i + 1
        } else {
            i
        };

        let mut cur_words: Vec<String> = Vec::new();
        let mut bx0 = 0i32;
        let mut by0 = 0i32;
        let mut bx1 = 0i32;
        let mut by1 = 0i32;

        for sp in &spans[line_start..j] {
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
                    avg_line_h: (by1 - by0).max(1),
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
                avg_line_h: (by1 - by0).max(1),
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
    let numeral = |c: char| "一二三四五六七八九十百零".contains(c);
    if numeral(first) && t.trim_start_matches(numeral).starts_with('、') {
        return true;
    }
    if let Some(rest) = t.strip_prefix('（') {
        let tail = rest.trim_start_matches(|c: char| numeral(c) || c.is_ascii_digit());
        if tail.len() < rest.len() && tail.starts_with('）') {
            return true;
        }
    }
    if let Some(rest) = t.strip_prefix('第') {
        let tail = rest.trim_start_matches(|c: char| numeral(c) || c.is_ascii_digit());
        if tail.len() < rest.len() && tail.starts_with(['章', '节', '篇']) {
            return true;
        }
    }
    // Numbered or lettered option prefix like "1. ", "2) ", "(1) ", "A. ", "B) "
    if first.is_ascii_digit() {
        let rest = t.trim_start_matches(|c: char| c.is_ascii_digit());
        if let Some(sub) = rest.strip_prefix('.') {
            let tail = sub.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
            if tail.len() < sub.len() && tail.starts_with(char::is_whitespace) {
                return true;
            }
        }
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

fn starts_with_unit_sentence_break(s: &str) -> bool {
    let t = s.trim_start();
    const UNITS: &[&str] = &["V. ", "A. ", "W. ", "N. ", "K. ", "F. ", "H. ", "C. ", "S. "];
    UNITS.iter().any(|u| t.starts_with(u))
}

fn is_standalone_ui_icon_glyph(s: &str) -> bool {
    let mut chars = s.trim().chars();
    let Some(ch) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    matches!(
        ch,
        'O' | 'o'
            | '0'
            | '○'
            | '●'
            | '◎'
            | '◉'
            | '◯'
            | '☐'
            | '☑'
            | '□'
            | '■'
            | '@'
            | '©'
            | '®'
            | '✓'
            | '✔'
            | '✗'
            | '✘'
            | '×'
    )
}

struct LineEntry {
    block: OcrBlock,
    is_list_start: bool,
}

/// Pair vertically stacked left-aligned UI radio-button / checkbox circle OCR artifacts
/// (e.g. sidebar `O` beside `Small`/`Standard`/`Large` or checklist items) with their
/// nearest same-baseline right-hand text label, remove the marker glyphs so they are never
/// translated, and preserve `is_list_start = true` on each paired label so list items stay
/// independent during paragraph grouping.
///
/// Accepts either:
/// - `>= 2` vertically aligned icon markers, OR
/// - a single square-ish standalone icon glyph directly to the left of a text line belonging
///   to a `>= 2`-row strictly left-aligned column where peer rows have an empty icon column
///   (protects periodic tables / two-column key-value tables and standalone prose `O`).
fn extract_lines_with_marker_evidence(lines: Vec<OcrBlock>) -> Vec<LineEntry> {
    if lines.len() < 3 {
        return lines
            .into_iter()
            .map(|block| LineEntry {
                block,
                is_list_start: false,
            })
            .collect();
    }

    // For each candidate icon glyph, find the nearest same-baseline right-hand text block.
    let mut radio_pairs: Vec<(usize, usize)> = Vec::new();
    let mut label_claimed = vec![false; lines.len()];
    for (i, a) in lines.iter().enumerate() {
        if !is_standalone_ui_icon_glyph(&a.text) {
            continue;
        }
        let max_gap = ((a.h as f32) * 3.5).round().max(36.0) as i32;
        let a_right = a.x + a.w;
        let a_bot = a.y + a.h;
        let best_label = lines
            .iter()
            .enumerate()
            .filter_map(|(j, b)| {
                if i == j || label_claimed[j] || is_standalone_ui_icon_glyph(&b.text) {
                    return None;
                }
                let gap_x = b.x - a_right;
                if gap_x < -2 || gap_x > max_gap {
                    return None;
                }
                let y_ov = a_bot.min(b.y + b.h) - a.y.max(b.y);
                let min_h = a.h.min(b.h).max(1);
                if y_ov * 100 >= min_h * 45 && b.text.trim().chars().count() >= 2 {
                    Some((j, gap_x.max(0)))
                } else {
                    None
                }
            })
            .min_by_key(|&(_, gap)| gap)
            .map(|(j, _)| j);
        if let Some(j) = best_label {
            label_claimed[j] = true;
            radio_pairs.push((i, j));
        }
    }

    if radio_pairs.is_empty() {
        return lines
            .into_iter()
            .map(|block| LineEntry {
                block,
                is_list_start: false,
            })
            .collect();
    }

    let mut to_remove = vec![false; lines.len()];
    let mut list_start = vec![false; lines.len()];

    for &(i, label_idx) in &radio_pairs {
        let a = &lines[i];
        let x_tol = a.h.max(12);
        let max_dy = (a.h * 12).max(160);
        let aligned_peers = radio_pairs
            .iter()
            .filter(|&&(j, _)| {
                if i == j {
                    return false;
                }
                let b = &lines[j];
                (a.x - b.x).abs() <= x_tol && (a.y - b.y).abs() <= max_dy
            })
            .count();
        if aligned_peers >= 1 {
            to_remove[i] = true;
            list_start[label_idx] = true;
            continue;
        }

        // Single-icon fallback: only remove when the icon is square-ish with a clear gap
        // directly left of a strictly left-aligned column of >= 2 text rows whose icon
        // slots are empty (never strips "O" beside "Oxygen" in a table where "N"/"C" sit left).
        let label = &lines[label_idx];
        let ref_h = a.h.max(label.h).max(12);
        let gap_x = label.x - (a.x + a.w);
        let min_gap = ((ref_h as f32) * 0.35).round().max(6.0) as i32;
        let square_icon = a.w * 100 <= a.h.max(1) * 165;
        if square_icon && gap_x >= min_gap {
            let col_tol = (ref_h / 2).max(8);
            let max_col_dy = (ref_h * 6).max(120);
            let icon_slot_lo = a.x - x_tol;
            let icon_slot_hi = a.x + a.w + x_tol;
            let col_peers: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter_map(|(k, c)| {
                    if k == i
                        || k == label_idx
                        || is_standalone_ui_icon_glyph(&c.text)
                        || c.text.trim().chars().count() < 2
                    {
                        return None;
                    }
                    let aligned_x = (c.x - label.x).abs() <= col_tol;
                    let near_y = (c.y - label.y).abs() <= max_col_dy;
                    let similar_h = c.h * 100 >= ref_h * 75 && c.h * 100 <= ref_h * 135;
                    if aligned_x && near_y && similar_h {
                        Some(k)
                    } else {
                        None
                    }
                })
                .collect();
            let peer_has_left_content = col_peers.iter().any(|&pk| {
                let p = &lines[pk];
                let p_bot = p.y + p.h;
                lines.iter().enumerate().any(|(m, other)| {
                    if m == i || m == pk || m == label_idx {
                        return false;
                    }
                    let y_ov = p_bot.min(other.y + other.h) - p.y.max(other.y);
                    let min_h = p.h.min(other.h).max(1);
                    y_ov * 100 >= min_h * 40
                        && other.x < icon_slot_hi
                        && other.x + other.w > icon_slot_lo
                        && !is_standalone_ui_icon_glyph(&other.text)
                })
            });
            if !col_peers.is_empty() && !peer_has_left_content {
                to_remove[i] = true;
                list_start[label_idx] = true;
                for pk in col_peers {
                    list_start[pk] = true;
                }
            }
        }
    }

    lines
        .into_iter()
        .enumerate()
        .filter_map(|(idx, block)| {
            if to_remove[idx] {
                None
            } else {
                Some(LineEntry {
                    block,
                    is_list_start: list_start[idx],
                })
            }
        })
        .collect()
}

fn median_i32(vals: &[i32]) -> i32 {
    if vals.is_empty() {
        return 0;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

fn is_prose_continuation_pair(prev_text: &str, next_text: &str) -> bool {
    let prev = prev_text.trim_end();
    let next = next_text.trim_start();
    let hyphen_wrap = prev.ends_with('-')
        && prev
            .chars()
            .rev()
            .nth(1)
            .map(|c| c.is_ascii_alphabetic())
            .unwrap_or(false)
        && next
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase())
            .unwrap_or(false);
    let unit_cont = starts_with_unit_sentence_break(next)
        && prev
            .chars()
            .last()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false);
    hyphen_wrap || unit_cont
}

fn is_definition_bullet_line(s: &str) -> bool {
    let t = s.trim_start();
    let Some(first) = t.chars().next() else {
        return false;
    };
    if !(first.is_ascii_uppercase() || is_cjk(first)) {
        return false;
    }
    let head: String = t.chars().take(48).collect();
    head.contains(" — ") || head.contains(" – ") || head.contains("—")
}

/// Detect colon-labeled bullet/changelog items such as `"macOS Space peek: ..."`,
/// `"Overlay popout layout: ..."`, or `"功能说明：..."` even when OCR drops the
/// leading `"•"` dot glyph.
fn is_colon_labeled_bullet_line(s: &str) -> bool {
    let t = s.trim_start();
    let Some(first) = t.chars().next() else {
        return false;
    };
    let first_token = t.split_whitespace().next().unwrap_or("");
    let starts_like_topic = first.is_ascii_uppercase()
        || is_cjk(first)
        || (first.is_ascii_lowercase()
            && first_token.chars().skip(1).any(|c| c.is_ascii_uppercase()));
    if !starts_like_topic {
        return false;
    }
    let mut colon_byte: Option<(usize, usize)> = None;
    for (char_idx, (byte_idx, ch)) in t.char_indices().enumerate() {
        if char_idx > 48 {
            break;
        }
        if ch == ':' && t[byte_idx + 1..].starts_with(' ') {
            colon_byte = Some((byte_idx, 2));
            break;
        }
        if ch == '：' {
            colon_byte = Some((byte_idx, ch.len_utf8()));
            break;
        }
    }
    let Some((idx, sep_len)) = colon_byte else {
        return false;
    };
    let label = t[..idx].trim();
    let rest = t[idx + sep_len..].trim();
    if label.chars().count() < 2 || rest.chars().count() < 2 {
        return false;
    }
    if label.contains(['.', '!', '?', ';', ',', '。', '！', '？', '；', '，', '/', '(', ')']) {
        return false;
    }
    let words = label.split_whitespace().count();
    (1..=6).contains(&words)
}

fn is_task_list_item_start(text: &str) -> bool {
    let Some(ch) = text.trim_start().chars().next() else {
        return false;
    };
    ch.is_ascii_uppercase() || ch.is_ascii_digit() || is_cjk(ch)
}

fn ends_mid_sentence_or_connector(text: &str) -> bool {
    let trimmed = text.trim_end();
    let Some(last_ch) = trimmed.chars().last() else {
        return false;
    };
    if matches!(
        last_ch,
        ',' | ';' | ':' | '(' | '[' | '-' | '—' | '–' | '，' | '；' | '：' | '、' | '（' | '【'
    ) {
        return true;
    }
    let Some(last_word) = trimmed.split_whitespace().last() else {
        return false;
    };
    let clean = last_word
        .trim_end_matches(['"', '\'', '”', '’', ')'])
        .to_ascii_lowercase();
    matches!(
        clean.as_str(),
        "the"
            | "a"
            | "an"
            | "of"
            | "to"
            | "in"
            | "on"
            | "at"
            | "by"
            | "for"
            | "with"
            | "from"
            | "and"
            | "or"
            | "but"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "that"
            | "which"
            | "as"
            | "into"
            | "this"
            | "these"
            | "those"
            | "its"
            | "their"
            | "your"
            | "our"
            | "not"
            | "no"
    )
}

/// Detect unmarked vertical UI/task lists (e.g. text-only crops without checkbox circles)
/// using local same-column geometry:
/// - `>= 4` consecutive left-aligned rows with uniform rhythm, generous gaps (`>= 0.70H`),
///   and ragged/alternating right edges (`>= 4H` span and `>= 2` adjacent jumps `>= 3H`), OR
/// - a conservative `3`-row task-list fallback requiring uniform rhythm, wide gaps (`>= 0.78H`),
///   moderate width (`<= 30H`), independent capitalized/digit/CJK row starts, and no
///   mid-sentence punctuation or trailing English connectors on the first two rows.
fn mark_unmarked_vertical_lists(entries: &mut [LineEntry]) {
    if entries.len() < 3 {
        return;
    }
    let mut visited = vec![false; entries.len()];
    let mut mark_list = vec![false; entries.len()];

    for start in 0..entries.len() {
        if visited[start] {
            continue;
        }
        let anchor_x = entries[start].block.x;
        let anchor_h = entries[start].block.h.max(12);
        let x_tol = (anchor_h / 2).max(10);
        let mut chain = vec![start];
        visited[start] = true;

        let mut last_y = entries[start].block.y;
        let mut last_h = anchor_h;
        for (j, entry) in entries.iter().enumerate().skip(start + 1) {
            if visited[j] {
                continue;
            }
            let b = &entry.block;
            if b.y <= last_y {
                continue;
            }
            if (b.x - anchor_x).abs() > x_tol {
                continue;
            }
            let max_step = (last_h.max(b.h) * 5).max(120);
            if b.y - last_y > max_step {
                break;
            }
            visited[j] = true;
            chain.push(j);
            last_y = b.y;
            last_h = b.h.max(12);
        }

        if chain.len() < 3 {
            continue;
        }

        let max_win = chain.len().min(6);
        for w_len in (4..=max_win).rev() {
            for win in chain.windows(w_len) {
                let hs: Vec<i32> = win.iter().map(|&i| entries[i].block.h.max(1)).collect();
                let med_h = median_i32(&hs).max(12);
                if hs
                    .iter()
                    .any(|&h| h * 100 < med_h * 80 || h * 100 > med_h * 125)
                {
                    continue;
                }

                let xs: Vec<i32> = win.iter().map(|&i| entries[i].block.x).collect();
                let x_min = *xs.iter().min().unwrap_or(&0);
                let x_max = *xs.iter().max().unwrap_or(&0);
                if x_max - x_min > (med_h / 2).max(8) {
                    continue;
                }

                let mut steps = Vec::with_capacity(w_len - 1);
                let mut gaps = Vec::with_capacity(w_len - 1);
                let mut has_prose_cont = false;
                let mut valid_steps = true;
                for pair in win.windows(2) {
                    let a = &entries[pair[0]].block;
                    let b = &entries[pair[1]].block;
                    let step = b.y - a.y;
                    if step <= 0 {
                        valid_steps = false;
                        break;
                    }
                    if is_prose_continuation_pair(&a.text, &b.text) {
                        has_prose_cont = true;
                        break;
                    }
                    steps.push(step);
                    gaps.push(b.y - (a.y + a.h));
                }
                if !valid_steps || has_prose_cont {
                    continue;
                }

                let med_step = median_i32(&steps);
                if med_step <= 0 {
                    continue;
                }
                if steps
                    .iter()
                    .any(|&s| (s - med_step).abs() * 100 > med_step * 15)
                {
                    continue;
                }
                let med_gap = median_i32(&gaps);
                if med_gap * 100 < med_h * 70 {
                    continue;
                }

                let rights: Vec<i32> = win
                    .iter()
                    .map(|&i| entries[i].block.x + entries[i].block.w)
                    .collect();
                let r_min = *rights.iter().min().unwrap_or(&0);
                let r_max = *rights.iter().max().unwrap_or(&0);
                if r_max - r_min < med_h * 4 {
                    continue;
                }
                let adj_jumps = rights
                    .windows(2)
                    .filter(|p| (p[1] - p[0]).abs() >= med_h * 3)
                    .count();
                if adj_jumps < 2 {
                    continue;
                }

                for &idx in win {
                    mark_list[idx] = true;
                }
            }
        }

        // Conservative 3-row task-list check for near-equal-width checklists (e.g. 3 status rows
        // with cropped icons) without disturbing normal 3-line prose paragraphs.
        for win in chain.windows(3) {
            if win.iter().any(|&idx| mark_list[idx]) {
                continue;
            }
            let hs: Vec<i32> = win.iter().map(|&i| entries[i].block.h.max(1)).collect();
            let med_h = median_i32(&hs).max(12);
            if hs
                .iter()
                .any(|&h| h * 100 < med_h * 80 || h * 100 > med_h * 125)
            {
                continue;
            }
            let xs: Vec<i32> = win.iter().map(|&i| entries[i].block.x).collect();
            let x_min = *xs.iter().min().unwrap_or(&0);
            let x_max = *xs.iter().max().unwrap_or(&0);
            if x_max - x_min > (med_h / 2).max(8) {
                continue;
            }
            let max_w = win.iter().map(|&i| entries[i].block.w).max().unwrap_or(0);
            if max_w > med_h * 30 {
                continue;
            }
            let b0 = &entries[win[0]].block;
            let b1 = &entries[win[1]].block;
            let b2 = &entries[win[2]].block;
            if !is_task_list_item_start(&b0.text)
                || !is_task_list_item_start(&b1.text)
                || !is_task_list_item_start(&b2.text)
            {
                continue;
            }
            if ends_mid_sentence_or_connector(&b0.text)
                || ends_mid_sentence_or_connector(&b1.text)
            {
                continue;
            }
            if is_prose_continuation_pair(&b0.text, &b1.text)
                || is_prose_continuation_pair(&b1.text, &b2.text)
            {
                continue;
            }
            let s0 = b1.y - b0.y;
            let s1 = b2.y - b1.y;
            if s0 <= 0 || s1 <= 0 {
                continue;
            }
            let med_step = (s0 + s1) / 2;
            if (s0 - med_step).abs() * 100 > med_step * 15
                || (s1 - med_step).abs() * 100 > med_step * 15
            {
                continue;
            }
            let g0 = b1.y - (b0.y + b0.h);
            let g1 = b2.y - (b1.y + b1.h);
            let min_gap = g0.min(g1);
            let max_gap = g0.max(g1);
            // Rows spaced > 1.80H are already separate blocks; capping prevents matching
            // unrelated cards/headers across large blank gaps.
            if min_gap * 100 < med_h * 78 || max_gap * 100 > med_h * 180 {
                continue;
            }
            for &idx in win {
                mark_list[idx] = true;
            }
        }
    }

    for (entry, is_list) in entries.iter_mut().zip(mark_list) {
        if is_list {
            entry.is_list_start = true;
        }
    }
}

/// Group OCR text lines into visual paragraphs / UI sections / options based on
/// vertical spacing, horizontal alignment, and font height similarity.
pub(super) fn group_lines_into_blocks(lines: Vec<OcrBlock>) -> Vec<OcrBlock> {
    group_around_regions(lines, &[])
}

pub(super) fn group_around_regions(
    mut lines: Vec<OcrBlock>,
    regions: &[super::ppocr::formula::Region],
) -> Vec<OcrBlock> {
    lines.retain(|l| !l.text.trim().is_empty() && l.w > 0 && l.h > 0);
    let mut entries = extract_lines_with_marker_evidence(lines);
    if entries.len() <= 1 {
        return entries
            .into_iter()
            .map(|mut e| {
                if e.block.avg_line_h <= 0 {
                    e.block.avg_line_h = e.block.h;
                }
                e.block
            })
            .collect();
    }
    entries.sort_by_key(|e| (e.block.y, e.block.x));
    mark_unmarked_vertical_lists(&mut entries);

    // Count nearby horizontal sibling columns on the same y-band for each line using an
    // exact symmetric forward sweep on y-sorted entries (O(N * K_band) instead of O(N^2)).
    let mut sibling_counts = vec![0usize; entries.len()];
    for i in 0..entries.len() {
        let a = &entries[i].block;
        let a_bot = a.y + a.h;
        let a_right = a.x + a.w;
        for j in (i + 1)..entries.len() {
            let b = &entries[j].block;
            if b.y >= a_bot {
                break;
            }
            let y_ov = a_bot.min(b.y + b.h) - a.y.max(b.y);
            let min_h = a.h.min(b.h).max(1);
            if y_ov * 100 < min_h * 50 {
                continue;
            }
            let x_ov = a_right.min(b.x + b.w) - a.x.max(b.x);
            if x_ov > 0 {
                continue;
            }
            let gap_x = (-x_ov).max(0);
            let max_table_gap = (min_h * 18).max(260);
            if gap_x <= max_table_gap {
                sibling_counts[i] += 1;
                sibling_counts[j] += 1;
            }
        }
    }

    struct AccBlock {
        text: String,
        x: i32,
        y: i32,
        right: i32,
        bottom: i32,
        sum_line_h: i32,
        last_line_x: i32,
        last_line_y: i32,
        sum_y_step: i32,
        last_line_w: i32,
        last_line_text: String,
        last_line_siblings: usize,
        line_count: usize,
        is_list_item: bool,
    }

    // Precompute suffix max line height so `active_accs` can safely retire blocks that are
    // strictly too far above the current and all remaining y-sorted lines to ever merge again.
    let mut suffix_max_h = vec![12i32; entries.len()];
    let mut running_max_h = 12i32;
    for i in (0..entries.len()).rev() {
        running_max_h = running_max_h.max(entries[i].block.h);
        suffix_max_h[i] = running_max_h;
    }

    let mut accs: Vec<AccBlock> = Vec::new();
    let mut active_accs: Vec<usize> = Vec::new();
    for (idx, entry) in entries.into_iter().enumerate() {
        let line = entry.block;
        let line_right = line.x + line.w;
        let line_bottom = line.y + line.h;
        let line_siblings = sibling_counts[idx];
        let line_is_confirmed_list_start = entry.is_list_start;
        let line_is_list = starts_with_list_marker(&line.text);
        let line_is_unit_cont = starts_with_unit_sentence_break(&line.text);
        let max_rem_h = suffix_max_h[idx];
        active_accs.retain(|&acc_idx| {
            let b = &accs[acc_idx];
            let avg_h = (b.sum_line_h / (b.line_count.max(1) as i32)).max(12);
            let max_ref_h = avg_h.max(max_rem_h).max(12);
            line.y - b.bottom <= (max_ref_h * 120) / 100
        });
        let mut merged = false;

        // Confirmed list-item starts (paired marker or unmarked vertical list) always begin
        // a new block instead of merging into the item above.
        if !line_is_confirmed_list_start {
            // Try to attach to the most recent compatible active block above
            for &acc_idx in active_accs.iter().rev() {
                let b = &mut accs[acc_idx];
                let x = b.x.min(line.x);
                let y = b.y.min(line.y);
                if regions.iter().any(|r| r.intersects(
                    x, y, b.right.max(line_right) - x, b.bottom.max(line_bottom) - y,
                )) {
                    continue;
                }
                let prev_ends_digit = b
                    .text
                    .trim_end()
                    .chars()
                    .last()
                    .map(|c| c.is_ascii_digit())
                    .unwrap_or(false);
                if line_is_list {
                    if !line_is_unit_cont {
                        break;
                    }
                    if !prev_ends_digit {
                        continue;
                    }
                }
                let x_overlap = line_right.min(b.right) - line.x.max(b.x);
                if x_overlap <= 0 {
                    continue;
                }
                let gap_y = line.y - b.bottom;
                let avg_h = (b.sum_line_h / (b.line_count.max(1) as i32)).max(12);
                let ref_h = avg_h.max(line.h).max(12);
                let y_step = line.y - b.last_line_y;
                let rhythm_ok = b.line_count >= 2
                    && b.sum_y_step > 0
                    && y_step > 0
                    && {
                        let avg_step = b.sum_y_step / ((b.line_count - 1) as i32);
                        y_step * 100 <= avg_step * 125 && gap_y <= (ref_h * 120) / 100
                    };
                // Reject lines that significantly overlap vertically (same horizontal row / columns)
                // and lines separated by more than ~85% of line height (or consistent paragraph rhythm).
                let y_close = gap_y >= -(ref_h / 3) && (gap_y <= (ref_h * 85) / 100 || rhythm_ok);
                if !y_close {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                let aligned_with_last_line =
                    b.line_count >= 2 && (line.x - b.last_line_x).abs() <= (ref_h / 2).max(10);
                let left_aligned =
                    (line.x - b.x).abs() <= ((ref_h * 3) / 2).max(24) || aligned_with_last_line;
                let right_aligned = (line_right - b.right).abs() <= ref_h.max(16);
                let line_starts_lower = line
                    .text
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase());
                // Use stricter height matching (1.22x) against a single-line block when the
                // next line starts a new sentence/heading (not lowercase or mid-sentence wrap),
                // so H1/H2 headings stay separate from body paragraphs while paragraphs with
                // a taller superscript/icon first line still stay together.
                let h_pct = if b.line_count == 1
                    && !line_starts_lower
                    && !ends_mid_sentence_or_connector(&b.last_line_text)
                {
                    122
                } else {
                    155
                };
                let similar_h = line.h * 100 <= avg_h * h_pct && avg_h * 100 <= line.h * h_pct;
                if !similar_h {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Keep colon-terminated lead-in lines ("Researchers identified several factors:")
                // and numbered single-line headings ("2. Why working less...") separate from
                // the paragraph or list below.
                let prev_trimmed = b.text.trim_end();
                let prev_is_colon_intro = b.line_count == 1
                    && prev_trimmed.ends_with([':', '：'])
                    && gap_y > (ref_h * 20) / 100
                    && !line_starts_lower;
                let prev_is_numbered_heading = b.line_count == 1
                    && b.is_list_item
                    && !line_starts_lower
                    && gap_y > (ref_h * 30) / 100;
                if prev_is_colon_intro || prev_is_numbered_heading {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Keep definition-style bullet items ("Better sleep — ...", "macOS Space peek: ...")
                // separate even when OCR misses the leading "•" dot glyph.
                if is_definition_bullet_line(&line.text)
                    || (is_colon_labeled_bullet_line(&line.text)
                        && !ends_mid_sentence_or_connector(&b.last_line_text))
                {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Keep indented list blocks separate from the unindented heading/intro above,
                // unless right-aligned (e.g. right-aligned multi-line table cells) or continuing
                // a hanging-indent bullet item aligned with the previous line.
                let list_hanging_indent =
                    b.is_list_item && line.x >= b.x && line.x <= b.x + ref_h * 3;
                let indent_jump = line.x > b.x + ref_h
                    && !right_aligned
                    && !line_starts_lower
                    && !aligned_with_last_line
                    && !list_hanging_indent;
                if indent_jump {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Split wrap-around prose bands when right margin expands abruptly past a floating
                // illustration (e.g. x=824 beside image -> x=993 below image) so the upper band
                // never paints over the image and the lower band never clips right-side tails.
                let right_jump_thresh = (ref_h * 5).max(100);
                if b.line_count >= 2 && line_right > b.right + right_jump_thresh {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Keep identical stacked table/list labels separate (e.g. 4x "Evaluation Board")
                if b.last_line_text.eq_ignore_ascii_case(line.text.trim()) {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Protect multi-column table rows from collapsing vertically while allowing:
                // (a) wide left-aligned prose lines (>= 14 * ref_h) beside sidebars, AND
                // (b) tight wrapped continuation lines inside the same table cell or paragraph tail
                //     (gap <= 0.55H and next line starts lowercase or previous ends mid-sentence/digit).
                let is_tight_continuation = gap_y <= (ref_h * 55) / 100
                    && (line_starts_lower
                        || ends_mid_sentence_or_connector(&b.last_line_text)
                        || b.last_line_text
                            .trim_end()
                            .chars()
                            .last()
                            .is_some_and(|c| c.is_ascii_digit()));
                let both_wide_prose = (line.x - b.x).abs() <= ref_h
                    && b.last_line_w >= ref_h * 14
                    && line.w >= ref_h * 14;
                let is_table_row_boundary = !both_wide_prose
                    && !is_tight_continuation
                    && ((b.last_line_siblings >= 2 && line_siblings >= 2)
                        || (b.last_line_siblings >= 1
                            && line_siblings >= 1
                            && b.last_line_w < ref_h * 14
                            && line.w < ref_h * 14));
                if is_table_row_boundary {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Keep short standalone vertical UI labels / menu items separate (e.g. "File" / "Edit")
                let both_short_labels = b.line_count == 1
                    && b.last_line_w < ref_h * 6
                    && line.w < ref_h * 6
                    && gap_y > (ref_h * 25) / 100;
                if both_short_labels {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Respect paragraph breaks when the previous line clearly ended a sentence early,
                // OR when the previous line left so much right-side whitespace that the next line's
                // first word would easily have fit on it (e.g. bullet items without trailing periods
                // whose "•" dot was missed by OCR).
                let block_w = (b.right - b.x).max(1);
                let prev_ended_short = b.line_count >= 2
                    && b.last_line_w * 100 < block_w * 72
                    && b.text
                        .trim_end()
                        .ends_with(['.', '!', '?', '。', '！', '？'])
                    && gap_y > (ref_h * 25) / 100;
                let last_line_right = b.last_line_x + b.last_line_w;
                let remaining_right = (b.right - last_line_right).max(0);
                let next_first_word_chars = line
                    .text
                    .split_whitespace()
                    .next()
                    .map(|w| w.chars().count() as i32)
                    .unwrap_or(0);
                let est_first_word_w = ((next_first_word_chars * ref_h) * 65) / 100;
                let prev_line_impossible_wrap = b.line_count >= 2
                    && block_w >= ref_h * 18
                    && b.last_line_w * 100 < block_w * 65
                    && remaining_right >= ref_h * 6
                    && remaining_right > (est_first_word_w * 17) / 10 + ref_h * 2
                    && line.w >= ref_h * 10
                    && !ends_mid_sentence_or_connector(&b.last_line_text)
                    && gap_y > (ref_h * 15) / 100;
                if prev_ended_short || prev_line_impossible_wrap {
                    if b.is_list_item {
                        break;
                    }
                    continue;
                }
                // Require left-alignment, right-alignment, OR substantial horizontal overlap (>= 55%)
                let min_w = line.w.min(b.right - b.x).max(1);
                let strong_overlap = x_overlap * 100 >= min_w * 55;
                if left_aligned || right_aligned || strong_overlap {
                    let is_cjk_or_punct = |c: char| {
                        is_cjk(c)
                            || matches!(
                                c,
                                '，' | '。' | '！' | '？' | '；' | '：' | '、' | '（' | '）' | '《'
                                    | '》' | '「' | '」' | '『' | '』' | '【' | '】' | '“' | '”'
                            )
                    };
                    let trimmed_line = line.text.trim();
                    let prev_cjk = b.text.chars().last().map(is_cjk_or_punct).unwrap_or(false);
                    let next_cjk = trimmed_line.chars().next().map(is_cjk_or_punct).unwrap_or(false);
                    // Rejoin hyphenated line wraps like "web-" + "based" -> "web-based" without space
                    let hyphen_wrap = b.text.ends_with('-')
                        && b.text
                            .chars()
                            .rev()
                            .nth(1)
                            .map(|c| c.is_ascii_alphabetic())
                            .unwrap_or(false)
                        && trimmed_line
                            .chars()
                            .next()
                            .map(|c| c.is_ascii_lowercase())
                            .unwrap_or(false);
                    if !(prev_cjk && next_cjk) && !hyphen_wrap {
                        b.text.push(' ');
                    }
                    b.text.push_str(trimmed_line);
                    b.x = b.x.min(line.x);
                    b.y = b.y.min(line.y);
                    b.right = b.right.max(line_right);
                    b.bottom = b.bottom.max(line_bottom);
                    b.sum_line_h = b.sum_line_h.saturating_add(line.h);
                    if y_step > 0 {
                        b.sum_y_step = b.sum_y_step.saturating_add(y_step);
                    }
                    b.last_line_x = line.x;
                    b.last_line_y = line.y;
                    b.last_line_w = line.w;
                    b.last_line_text = trimmed_line.to_string();
                    b.last_line_siblings = line_siblings;
                    b.line_count += 1;
                    merged = true;
                    break;
                }
                if b.is_list_item {
                    break;
                }
            }
        }
        if !merged {
            let trimmed_line = line.text.trim().to_string();
            accs.push(AccBlock {
                text: trimmed_line.clone(),
                x: line.x,
                y: line.y,
                right: line_right,
                bottom: line_bottom,
                sum_line_h: line.h,
                last_line_x: line.x,
                last_line_y: line.y,
                sum_y_step: 0,
                last_line_w: line.w,
                last_line_text: trimmed_line,
                last_line_siblings: line_siblings,
                line_count: 1,
                is_list_item: line_is_confirmed_list_start || (line_is_list && !line_is_unit_cont),
            });
            active_accs.push(accs.len() - 1);
        }
    }

    let mut out: Vec<OcrBlock> = accs
        .into_iter()
        .map(|b| {
            let line_count = b.line_count.max(1);
            OcrBlock {
                text: clean_ocr_text(&b.text),
                x: b.x,
                y: b.y,
                w: (b.right - b.x).max(1),
                h: (b.bottom - b.y).max(1),
                line_count,
                avg_line_h: (b.sum_line_h / line_count as i32).max(1),
            }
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

    #[test]
    fn stacked_bga_zero_runs_filtered_while_preserving_top_view_and_a1() {
        let mut spans = Vec::new();
        for r in 0..12usize {
            let y0 = 236 + (r as i32) * 13;
            spans.push(WordSpan {
                text: if r == 11 {
                    "oooooooooooo".into()
                } else {
                    "000000000000".into()
                },
                x0: 583,
                y0,
                x1: 730,
                y1: y0 + 10,
                line_id: r,
            });
        }
        spans.push(WordSpan {
            text: "TOP".into(),
            x0: 610,
            y0: 210,
            x1: 645,
            y1: 224,
            line_id: 20,
        });
        spans.push(WordSpan {
            text: "VIEW".into(),
            x0: 650,
            y0: 210,
            x1: 690,
            y1: 224,
            line_id: 20,
        });
        spans.push(WordSpan {
            text: "A1".into(),
            x0: 560,
            y0: 236,
            x1: 576,
            y1: 248,
            line_id: 0,
        });
        let (kept, filtered_any) = filter_dense_graphic_words(spans);
        assert!(filtered_any);
        let texts: Vec<&str> = kept.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["TOP", "VIEW", "A1"]);
    }

    #[test]
    fn cross_line_unit_v_merges_with_preceding_number() {
        let lines = vec![
            OcrBlock {
                text: "input range of 0 V to 1.25".into(),
                x: 546,
                y: 390,
                w: 380,
                h: 14,
                line_count: 1,
                avg_line_h: 14,
            },
            OcrBlock {
                text: "V. When enabled, the ADC is free running.".into(),
                x: 546,
                y: 407,
                w: 390,
                h: 14,
                line_count: 1,
                avg_line_h: 14,
            },
        ];
        let blocks = group_lines_into_blocks(lines);
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].text.contains("1.25 V. When enabled"));
    }

    #[test]
    fn four_evaluation_board_table_rows_stay_separate() {
        let mut lines = Vec::new();
        for (i, y) in [1029, 1051, 1073, 1095].into_iter().enumerate() {
            lines.push(OcrBlock {
                text: format!("FMCOMMS{}", i + 2),
                x: 320,
                y,
                w: 110,
                h: 12,
                line_count: 1,
                avg_line_h: 12,
            });
            lines.push(OcrBlock {
                text: "Evaluation Board".into(),
                x: 572,
                y,
                w: 88,
                h: 12,
                line_count: 1,
                avg_line_h: 12,
            });
        }
        let blocks = group_lines_into_blocks(lines);
        let eval_blocks: Vec<&OcrBlock> = blocks
            .iter()
            .filter(|b| b.text == "Evaluation Board")
            .collect();
        assert_eq!(eval_blocks.len(), 4);
    }

    #[test]
    fn wiki_prose_not_split_by_far_sidebar_radio_buttons_and_rejoins_hyphen() {
        let lines = vec![
            OcrBlock { text: "Wikis are powered by wiki software. Being".into(), x: 57, y: 557, w: 750, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "a form of content management, other web-".into(), x: 58, y: 596, w: 715, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "based systems differ in that the".into(), x: 58, y: 635, w: 766, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "content is created with very little".into(), x: 58, y: 674, w: 752, h: 22, line_count: 1, avg_line_h: 0 },
            // Far-away right sidebar radio buttons (680px away from prose right edge)
            OcrBlock { text: "O".into(), x: 1504, y: 596, w: 18, h: 18, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Light".into(), x: 1541, y: 596, w: 46, h: 18, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "O".into(), x: 1504, y: 635, w: 18, h: 18, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Dark".into(), x: 1541, y: 635, w: 42, h: 18, line_count: 1, avg_line_h: 0 },
        ];
        let blocks = group_lines_into_blocks(lines);
        // Radio circles "O" stripped so no stray "氧" block is emitted
        assert!(!blocks.iter().any(|b| b.text == "O"));
        // Body prose stays intact as 1 merged paragraph with "web-based" rejoined
        let prose: Vec<&OcrBlock> = blocks.iter().filter(|b| b.x < 100).collect();
        assert_eq!(prose.len(), 1);
        assert!(prose[0].text.contains("other web-based systems"));
        assert!(blocks.iter().any(|b| b.text == "Light"));
        assert!(blocks.iter().any(|b| b.text == "Dark"));
    }

    #[test]
    fn wrap_around_prose_splits_cleanly_below_floating_image() {
        let lines = vec![
            OcrBlock { text: "First narrow line beside illustration".into(), x: 58, y: 557, w: 760, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Second narrow line beside illustration".into(), x: 58, y: 596, w: 766, h: 22, line_count: 1, avg_line_h: 0 },
            // Below the floating image (which starts at x=861), prose expands to x=993
            OcrBlock { text: "Wider line extending beneath the floating illustration to the right margin".into(), x: 58, y: 635, w: 935, h: 22, line_count: 1, avg_line_h: 0 },
        ];
        let blocks = group_lines_into_blocks(lines);
        assert_eq!(blocks.len(), 2);
        // Upper band stays strictly left of the image at x=861
        assert!(blocks[0].x + blocks[0].w <= 830);
        // Lower band covers full width
        assert!(blocks[1].x + blocks[1].w >= 990);
    }

    #[test]
    fn task_rows_stay_independent_across_crop_changes() {
        let labels = [
            "Fix mini UI selection, layout, and remove badge",
            "Run CI for Part 1 UI changes",
            "Fix core privacy and storage safety (B1-B5)",
            "Run CI for Part 2 core changes",
            "Replace local hoverdict.exe for testing",
        ];
        let ys = [26, 68, 109, 152, 194];
        let ws = [444, 260, 399, 287, 361];
        for hs in [
            [22, 22, 23, 22, 21],
            [21, 22, 22, 22, 21],
            [22, 22, 22, 22, 21],
            [22, 22, 23, 21, 21],
            [22, 21, 23, 21, 21],
            [22, 22, 23, 22, 22],
        ] {
            for markers in [false, true] {
                let mut lines: Vec<OcrBlock> = (0..5)
                    .map(|i| OcrBlock {
                        text: labels[i].into(),
                        x: 119,
                        y: ys[i],
                        w: ws[i],
                        h: hs[i],
                        line_count: 1,
                        avg_line_h: hs[i],
                    })
                    .collect();
                if markers {
                    for y in [67, 109, 151, 193] {
                        lines.push(OcrBlock {
                            text: "O".into(),
                            x: 78,
                            y,
                            w: 20,
                            h: 20,
                            line_count: 1,
                            avg_line_h: 20,
                        });
                    }
                }
                let result = group_lines_into_blocks(lines);
                assert_eq!(result.len(), 5, "markers={markers}, heights={hs:?}");
                for (i, b) in result.iter().enumerate() {
                    assert_eq!(b.text, labels[i]);
                    assert_eq!(
                        (b.x, b.y, b.w, b.h, b.line_count),
                        (119, ys[i], ws[i], hs[i], 1)
                    );
                }
            }
        }
    }

    #[test]
    fn same_line_radio_glyph_splits_and_marks_list_items() {
        let spans = vec![
            WordSpan { text: "O".into(), x0: 78, y0: 67, x1: 98, y1: 87, line_id: 1 },
            WordSpan { text: "Run".into(), x0: 119, y0: 68, x1: 155, y1: 90, line_id: 1 },
            WordSpan { text: "CI".into(), x0: 162, y0: 68, x1: 185, y1: 90, line_id: 1 },
            WordSpan { text: "O".into(), x0: 78, y0: 109, x1: 98, y1: 129, line_id: 2 },
            WordSpan { text: "Fix".into(), x0: 119, y0: 109, x1: 150, y1: 132, line_id: 2 },
            WordSpan { text: "core".into(), x0: 157, y0: 109, x1: 200, y1: 132, line_id: 2 },
        ];
        let lines = build_line_blocks_from_spans(spans);
        let blocks = group_lines_into_blocks(lines);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "Run CI");
        assert_eq!(blocks[1].text, "Fix core");
        assert_eq!(blocks[0].x, 119);
        assert_eq!(blocks[1].x, 119);
    }

    #[test]
    fn multiline_task_continuation_stays_with_own_item() {
        let lines = vec![
            OcrBlock { text: "First task item".into(), x: 119, y: 26, w: 300, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "O".into(), x: 78, y: 67, w: 20, h: 20, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Second task with a wrapped".into(), x: 119, y: 68, w: 380, h: 22, line_count: 1, avg_line_h: 0 },
            // Tightly-spaced continuation line belonging to item #2
            OcrBlock { text: "continuation line here".into(), x: 119, y: 94, w: 240, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "O".into(), x: 78, y: 136, w: 20, h: 20, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Third task item".into(), x: 119, y: 137, w: 260, h: 22, line_count: 1, avg_line_h: 0 },
        ];
        let blocks = group_lines_into_blocks(lines);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].text, "First task item");
        assert_eq!(blocks[1].text, "Second task with a wrapped continuation line here");
        assert_eq!(blocks[1].line_count, 2);
        assert_eq!(blocks[2].text, "Third task item");
    }

    #[test]
    fn three_row_task_list_single_o_and_native_at_icon_stay_clean() {
        // PP-OCR case: only row 3 emitted standalone "O"; rows 1 & 2 icons were skipped.
        let ppocr_lines = vec![
            OcrBlock { text: "Inspect PDF page dimensions and rotations".into(), x: 84, y: 38, w: 409, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Extract and straighten all original diagrams".into(), x: 84, y: 81, w: 402, h: 21, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "O".into(), x: 42, y: 124, w: 19, h: 19, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Rebuild PDF with embedded diagrams and verify".into(), x: 84, y: 123, w: 459, h: 21, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Rendering gridded page previews to locate exact diagram bounds 2m 7s >".into(), x: 34, y: 187, w: 735, h: 21, line_count: 1, avg_line_h: 0 },
        ];
        let grouped_ppocr = group_lines_into_blocks(ppocr_lines);
        assert_eq!(grouped_ppocr.len(), 4);
        assert!(!grouped_ppocr.iter().any(|b| b.text == "O"));
        assert_eq!(grouped_ppocr[0].x, 84);
        assert_eq!(grouped_ppocr[1].x, 84);
        assert_eq!(grouped_ppocr[2].x, 84);

        // Windows Native case: row 1 starts with "@" on same line_id, row 3 starts with "O".
        let spans = vec![
            WordSpan { text: "@".into(), x0: 42, y0: 39, x1: 61, y1: 58, line_id: 1 },
            WordSpan { text: "Inspect".into(), x0: 84, y0: 38, x1: 150, y1: 60, line_id: 1 },
            WordSpan { text: "PDF".into(), x0: 156, y0: 38, x1: 196, y1: 60, line_id: 1 },
            WordSpan { text: "Extract".into(), x0: 84, y0: 81, x1: 150, y1: 102, line_id: 2 },
            WordSpan { text: "diagrams".into(), x0: 156, y0: 81, x1: 245, y1: 102, line_id: 2 },
            WordSpan { text: "O".into(), x0: 42, y0: 124, x1: 61, y1: 143, line_id: 3 },
            WordSpan { text: "Rebuild".into(), x0: 84, y0: 123, x1: 155, y1: 144, line_id: 3 },
            WordSpan { text: "PDF".into(), x0: 161, y0: 123, x1: 201, y1: 144, line_id: 3 },
        ];
        let native_lines = build_line_blocks_from_spans(spans);
        let grouped_native = group_lines_into_blocks(native_lines);
        assert_eq!(grouped_native.len(), 3);
        assert_eq!(grouped_native[0].text, "Inspect PDF");
        assert_eq!(grouped_native[0].x, 84);
        assert_eq!(grouped_native[2].text, "Rebuild PDF");
        assert_eq!(grouped_native[2].x, 84);
    }

    #[test]
    fn unmarked_three_row_task_list_splits_but_three_line_prose_merges() {
        // 3 near-equal-width task rows without any icons
        let tasks = vec![
            OcrBlock { text: "Inspect PDF page dimensions and rotations".into(), x: 84, y: 38, w: 409, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Extract and straighten all original diagrams".into(), x: 84, y: 81, w: 402, h: 21, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Rebuild PDF with embedded diagrams and verify".into(), x: 84, y: 123, w: 459, h: 21, line_count: 1, avg_line_h: 0 },
        ];
        assert_eq!(group_lines_into_blocks(tasks).len(), 3);

        // Normal 3-line prose paragraph (tight 45%H leading) stays merged
        let prose = vec![
            OcrBlock { text: "This tool inspects every page of the".into(), x: 84, y: 38, w: 410, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "document and extracts diagrams from each".into(), x: 84, y: 70, w: 415, h: 21, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "section without modifying original layout.".into(), x: 84, y: 102, w: 425, h: 21, line_count: 1, avg_line_h: 0 },
        ];
        let gap = super::super::ppocr::formula::Region {
            inline: true,
            left: 120, right: 190, top: 62, bottom: 68,
        };
        assert_eq!(group_around_regions(prose.clone(), &[gap]).len(), 2);
        assert_eq!(group_lines_into_blocks(prose).len(), 1);

        // Wide-leading 3-line prose paragraph (68%H leading, <= 85%H merge cap) also stays merged
        let wide_prose = vec![
            OcrBlock { text: "This tool inspects every page of the".into(), x: 84, y: 38, w: 410, h: 22, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "document and extracts diagrams from each".into(), x: 84, y: 74, w: 415, h: 21, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "section without modifying original layout.".into(), x: 84, y: 110, w: 425, h: 21, line_count: 1, avg_line_h: 0 },
        ];
        assert_eq!(group_lines_into_blocks(wide_prose).len(), 1);
    }

    #[test]
    fn chapter_boundaries_do_not_merge_into_the_previous_entry() {
        for text in ["一、前言", "（十二）设置", "第12章 参数", "2.3.1 Power"] {
            assert!(starts_with_list_marker(text));
        }
        assert!(!starts_with_list_marker("3.3V 输入"));
    }

    #[test]
    fn single_o_in_two_column_table_is_not_stripped() {
        let table = vec![
            OcrBlock { text: "O".into(), x: 40, y: 20, w: 16, h: 18, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Oxygen".into(), x: 80, y: 20, w: 72, h: 18, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "N".into(), x: 40, y: 50, w: 16, h: 18, line_count: 1, avg_line_h: 0 },
            OcrBlock { text: "Nitrogen".into(), x: 80, y: 50, w: 80, h: 18, line_count: 1, avg_line_h: 0 },
        ];
        let grouped = group_lines_into_blocks(table);
        assert!(grouped.iter().any(|b| b.text == "O"));
        assert!(grouped.iter().any(|b| b.text == "N"));
    }

    #[test]
    fn release_note_bullets_stay_separated_and_keep_hanging_indent_tails() {
        // Models a GitHub release-note bullet list where OCR omits "•" on some items
        // (bullets 1, 2, 4, 5) and includes "•" on others (bullets 3, 6), with bullet 6's
        // capitalized 3rd line aligned to the hanging-indent text column (x=58 vs "•" x=40).
        let lines = vec![
            OcrBlock {
                text: "Squash and merge Great_alchemy into main for v0.5.7 release:".into(),
                x: 24, y: 20, w: 460, h: 16, line_count: 1, avg_line_h: 16,
            },
            // Bullet 1 (OCR missed "•")
            OcrBlock {
                text: "macOS Space peek: unified external-space-peek + local winit Space handler toggling NSWindow.alphaValue idempotently".into(),
                x: 58, y: 56, w: 860, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "(eliminates black flash on Space release)".into(),
                x: 58, y: 78, w: 320, h: 16, line_count: 1, avg_line_h: 16,
            },
            // Bullet 2 (OCR missed "•")
            OcrBlock {
                text: "macOS collapsed overlay markers: expose only underline + corner dot in CAShapeLayer mask (eliminates solid black bars".into(),
                x: 58, y: 104, w: 870, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "on softbuffer) + Retina-scaled region cache key".into(),
                x: 58, y: 126, w: 370, h: 16, line_count: 1, avg_line_h: 16,
            },
            // Bullet 3 (OCR detected "•" at x=40)
            OcrBlock {
                text: "• Overlay popout layout: fix top-toolbar win_h +32px bound error and add vertical overlap avoidance for revealed cards".into(),
                x: 40, y: 152, w: 880, h: 16, line_count: 1, avg_line_h: 16,
            },
            // Bullet 4 (OCR missed "•")
            OcrBlock {
                text: "macOS permissions: replace auto/negated TCC reset with explicit per-service selector, captured tccutil output, and".into(),
                x: 58, y: 178, w: 850, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "decoupled startup check; remove auto-reset from install.sh".into(),
                x: 58, y: 200, w: 430, h: 16, line_count: 1, avg_line_h: 16,
            },
            // Bullet 5 (OCR missed "•")
            OcrBlock {
                text: "macOS selection & listener: return real status from hd_enable_ax_manual, interior drag-retry point, shortcut reuse of recent".into(),
                x: 58, y: 226, w: 870, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "gesture anchor, and CGEventTap listener refresh".into(),
                x: 58, y: 248, w: 360, h: 16, line_count: 1, avg_line_h: 16,
            },
            // Bullet 6 (OCR detected "•" at x=40; lines 2 & 3 at hanging indent x=58)
            OcrBlock {
                text: "• Defaults & hardening: enable ocr_overlay_replace and selection_overlay_replace on fresh install (preserving existing".into(),
                x: 40, y: 274, w: 880, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "configs), separate overlay errors from copied text, warn & skip auto-copy on >8000-char truncation, and poll-bounded".into(),
                x: 58, y: 296, w: 860, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "Vision helper requests".into(),
                x: 58, y: 318, w: 170, h: 16, line_count: 1, avg_line_h: 16,
            },
        ];
        let grouped = group_lines_into_blocks(lines);
        // 1 intro + 6 independent bullet blocks = 7 blocks total
        assert_eq!(grouped.len(), 7, "got blocks: {grouped:#?}");
        assert!(grouped[1].text.starts_with("macOS Space peek:"));
        assert!(grouped[1].text.ends_with("(eliminates black flash on Space release)"));
        assert!(grouped[2].text.starts_with("macOS collapsed overlay markers:"));
        assert!(grouped[4].text.starts_with("macOS permissions:"));
        assert!(grouped[5].text.starts_with("macOS selection & listener:"));
        assert!(grouped[6].text.starts_with("• Defaults & hardening:"));
        assert!(grouped[6].text.ends_with("Vision helper requests"));
        assert_eq!(grouped[6].line_count, 3);
    }

    #[test]
    fn unlabeled_multiline_bullets_split_on_impossible_wrap_while_long_url_stays_merged() {
        // Two 2-line bullets without colons or trailing periods: short 2nd line cannot
        // soft-wrap into the next bullet's short first word ("Add").
        let bullets = vec![
            OcrBlock {
                text: "Unified external space peek and local handler toggling window alpha value idempotently".into(),
                x: 58, y: 50, w: 840, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "(eliminates black flash on release)".into(),
                x: 58, y: 72, w: 280, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "Add vertical overlap avoidance for revealed cards when the top toolbar expands".into(),
                x: 58, y: 98, w: 820, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "across multiple monitors".into(),
                x: 58, y: 120, w: 200, h: 16, line_count: 1, avg_line_h: 16,
            },
        ];
        let grouped = group_lines_into_blocks(bullets);
        assert_eq!(grouped.len(), 2);

        // Normal paragraph whose 2nd line is short only because line 3 begins with a huge URL
        // must remain 1 merged paragraph.
        let with_url = vec![
            OcrBlock {
                text: "For complete installation instructions and troubleshooting notes across all supported platforms".into(),
                x: 58, y: 50, w: 840, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "please refer directly to the repository page at".into(),
                x: 58, y: 72, w: 410, h: 16, line_count: 1, avg_line_h: 16,
            },
            OcrBlock {
                text: "https://github.com/example-organization/super-long-repository-documentation-url".into(),
                x: 58, y: 94, w: 690, h: 16, line_count: 1, avg_line_h: 16,
            },
        ];
        let grouped_url = group_lines_into_blocks(with_url);
        assert_eq!(grouped_url.len(), 1);
    }
}
