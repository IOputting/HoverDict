//! OCR token normalization, mixed-script box splitting, and cursor word refinement.

mod cjk_seg;
mod hit;
mod vote;

#[cfg(test)]
pub(super) use hit::{hit_test, merge_tight_fragments};
#[cfg(any(target_os = "windows", test))]
pub(super) use hit::{find_mixed_latin_reocr_rects, hit_test_below_icon};
#[cfg(test)]
pub(super) use hit::find_mixed_latin_reocr_rect;
pub(super) use hit::hit_test_candidate;
pub(super) use vote::{has_consensus_early_return, select_best_candidate, HitCandidate, HitTier};

use crate::core::text::{is_known_tech_token, preserve_tech_token};

const PUNCT_STRIP: &[char] = &[
    ' ', '\t', '\r', '\n', '.', ',', ';', ':', '!', '?', '"', '\'', '(', ')', '[', ']', '{', '}',
    '<', '>', '«', '»', '‹', '›', '“', '”', '‘', '’', '/', '\\', '|', '`', '~', '@', '#', '$', '%',
    '^', '&', '*', '+', '=', '—', '–', '-', '_', '•', '·', '‧', '∙', '°', '¬', '¦', '§', '¨', '…',
    '™', '®', '©', '†', '‡', '→', '←', '↑', '↓', '▾', '▸', '▶', '▼', '★', '☆', '✓', '✔', '✕', '✖',
    '×', '≡', '「', '」', '『', '』', '【', '】', '《', '》', '〈', '〉', '（', '）', '、', '，', '。',
    '；', '：', '！', '？', '～', '．',
];

pub(super) fn is_cjk_punct_char(c: char) -> bool {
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
            | '“'
            | '”'
            | '‘'
            | '’'
    )
}

/// Match a known technical identifier (`C++`, `g++`, `C#`, `F#`, `.NET`) starting at `idx`
/// with clean non-alphanumeric boundaries so mixed-script and compound splitting keep it intact.
fn match_tech_token_at(chars: &[char], idx: usize) -> Option<usize> {
    if idx > 0 && chars[idx - 1].is_ascii_alphanumeric() {
        return None;
    }
    const TECHS: &[&[u8]] = &[b".net", b"c++", b"g++", b"c#", b"f#"];
    for pat in TECHS {
        let end = idx + pat.len();
        if end > chars.len() {
            continue;
        }
        let matches_pat = pat.iter().enumerate().all(|(k, &b)| {
            chars[idx + k].is_ascii() && chars[idx + k].to_ascii_lowercase() as u8 == b
        });
        if !matches_pat {
            continue;
        }
        let next_is_alnum = chars.get(end).is_some_and(|c| c.is_ascii_alphanumeric());
        if !next_is_alnum {
            return Some(end);
        }
    }
    None
}

/// True when the raw OCR box contains only punctuation/whitespace (no lookup word).
pub(super) fn is_punct_only(raw: &str) -> bool {
    clean_word_token(raw).is_empty()
}

/// True when a tiny box is a classic OCR misread of the Chinese full stop `。` (`o`, `O`, `0`, `°`, `〇`)
/// or vertical stroke `丨`. When immediately adjacent to CJK on the same row, it must act as a
/// punctuation boundary rather than a bogus 1-letter English lookup hit.
pub(super) fn is_cjk_period_misread(raw: &str) -> bool {
    matches!(raw.trim(), "o" | "O" | "0" | "°" | "。" | "〇" | "丨")
}

/// Clean OCR noise characters (e.g. `æ`, `•`, `#`, `_`) that frequently stick to English words
/// when an OCR engine misreads wallpaper texture or drop-shadows next to glyphs.
pub(super) fn clean_word_token(raw: &str) -> String {
    if let Some(tech) = preserve_tech_token(raw) {
        return tech;
    }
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
        // Remove interior bullet/hash/quote noise injected between letters
        if s.chars().any(|c| matches!(c, '•' | '·' | '#' | '¦' | '"' | '`' | '¨')) {
            s = s
                .chars()
                .filter(|&c| !matches!(c, '•' | '·' | '#' | '¦' | '"' | '`' | '¨'))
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
    /// True display DPI scale factor (e.g. 1.0, 1.5, 2.0) of the captured monitor.
    /// Values <= 0.0 fall back to heuristic detection.
    pub dpi_scale: f32,
    /// Per-scenario OCR routing for hover lookup (`system` or `ppocr_v6` with Det+Rec choice).
    pub ocr_route: crate::core::config::OcrRouteConfig,
    /// Configured CPU thread count for ONNX Runtime (0 = auto).
    pub ocr_cpu_threads: u32,
}

#[derive(Debug, Clone)]
pub(super) struct OcrBox {
    pub(super) text: String,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) w: i32,
    pub(super) h: i32,
}


pub(super) fn is_cjk(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FFF).contains(&cp) || (0x3040..=0x30FF).contains(&cp) || (0xAC00..=0xD7AF).contains(&cp)
}

fn visual_char_weight(ch: char) -> i32 {
    if is_cjk(ch) || is_cjk_punct_char(ch) {
        16
    } else {
        10
    }
}

/// Split leading/trailing punctuation off non-CJK word boxes (e.g. `"hover。"`, `"(hello),"`)
/// with proportional horizontal geometry so hovering directly over outer punctuation does not
/// register as `HitTier::Inside` the word, while preserving known tech tokens (`C++`, `.NET`).
pub(super) fn split_outer_punct_boxes(boxes: &[OcrBox]) -> Vec<OcrBox> {
    let mut out = Vec::with_capacity(boxes.len());
    for b in boxes {
        if b.text.is_empty() || b.text.chars().any(is_cjk) || is_punct_only(&b.text) {
            out.push(b.clone());
            continue;
        }
        let chars: Vec<char> = b.text.chars().collect();
        let n = chars.len();
        if n <= 1 {
            out.push(b.clone());
            continue;
        }
        // Preserve leading '.' in `.NET` and trailing '+'/'#' in `C++`/`C#`/`F#`/`g++`.
        let mut core_start = 0usize;
        while core_start < n && PUNCT_STRIP.contains(&chars[core_start]) {
            if match_tech_token_at(&chars, core_start).is_some() {
                break;
            }
            core_start += 1;
        }
        let mut core_end = n;
        while core_end > core_start && PUNCT_STRIP.contains(&chars[core_end - 1]) {
            let slice_str: String = chars[core_start..core_end].iter().collect();
            if is_known_tech_token(&slice_str) {
                break;
            }
            core_end -= 1;
        }
        if (core_start == 0 && core_end == n) || core_start >= core_end {
            out.push(b.clone());
            continue;
        }

        let mut prefix_w = Vec::with_capacity(n + 1);
        prefix_w.push(0i32);
        let mut acc = 0i32;
        for &ch in &chars {
            acc += visual_char_weight(ch);
            prefix_w.push(acc);
        }
        let total_w = acc.max(1) as f32;
        let mut emit = |start: usize, end: usize| {
            if start >= end {
                return;
            }
            let sub_text: String = chars[start..end].iter().collect();
            let sx = b.x + ((prefix_w[start] as f32 / total_w) * b.w as f32).round() as i32;
            let ex = b.x + ((prefix_w[end] as f32 / total_w) * b.w as f32).round() as i32;
            out.push(OcrBox {
                text: sub_text,
                x: sx,
                y: b.y,
                w: (ex - sx).max(1),
                h: b.h,
            });
        };
        emit(0, core_start);
        emit(core_start, core_end);
        emit(core_end, n);
    }
    out
}

/// Split OCR boxes that mix CJK with Latin, technical tokens (`C++`, `.NET`), digits, or
/// punctuation (e.g. `"点击Download下载"`, `"学习C++编程"`, `"保存，取消"`) into separate
/// script-pure / punctuation-boundary boxes with proportional horizontal bounds.
pub(super) fn split_mixed_script_boxes(boxes: &[OcrBox]) -> Vec<OcrBox> {
    let mut out = Vec::with_capacity(boxes.len());
    for b in boxes {
        let chars: Vec<char> = b.text.chars().collect();
        let has_cjk = chars.iter().any(|&c| is_cjk(c));
        let has_non_cjk = chars.iter().any(|&c| !is_cjk(c));
        if !(has_cjk && has_non_cjk) {
            out.push(b.clone());
            continue;
        }
        let mut prefix_w = Vec::with_capacity(chars.len() + 1);
        prefix_w.push(0i32);
        let mut acc = 0i32;
        for &ch in &chars {
            acc += visual_char_weight(ch);
            prefix_w.push(acc);
        }
        let total_w = acc.max(1) as f32;
        let emit = |out: &mut Vec<OcrBox>, start: usize, end: usize| {
            let sub_text: String = chars[start..end].iter().collect();
            let sx = b.x + ((prefix_w[start] as f32 / total_w) * b.w as f32).round() as i32;
            let ex = b.x + ((prefix_w[end] as f32 / total_w) * b.w as f32).round() as i32;
            out.push(OcrBox {
                text: sub_text,
                x: sx,
                y: b.y,
                w: (ex - sx).max(1),
                h: b.h,
            });
        };
        let mut i = 0;
        let mut pushed_any = false;
        while i < chars.len() {
            if is_cjk(chars[i]) {
                let start = i;
                while i < chars.len() && is_cjk(chars[i]) {
                    i += 1;
                }
                emit(&mut out, start, i);
                pushed_any = true;
            } else if let Some(end) = match_tech_token_at(&chars, i) {
                emit(&mut out, i, end);
                i = end;
                pushed_any = true;
            } else if chars[i].is_ascii_alphanumeric() {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '_' | '-' | '.' | '\''))
                {
                    i += 1;
                }
                emit(&mut out, start, i);
                pushed_any = true;
            } else if is_cjk_punct_char(chars[i]) {
                let start = i;
                while i < chars.len() && is_cjk_punct_char(chars[i]) {
                    i += 1;
                }
                emit(&mut out, start, i);
                pushed_any = true;
            } else if !chars[i].is_whitespace() {
                let start = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && !is_cjk(chars[i])
                    && !is_cjk_punct_char(chars[i])
                    && !chars[i].is_ascii_alphanumeric()
                    && match_tech_token_at(&chars, i).is_none()
                {
                    i += 1;
                }
                emit(&mut out, start, i);
                pushed_any = true;
            } else {
                i += 1;
            }
        }
        if !pushed_any {
            out.push(b.clone());
        }
    }
    out
}

/// Drop English-only OCR boxes that geometrically overlap any CJK box detected by a
/// CJK-capable engine on the same image. When Chinese and English appear without spaces
/// (e.g. "本项目叫Forbric听" or "你的modloader连LiquidBounce都加载不了"), an English-only
/// engine hallucinates CJK glyphs as Latin/digits/diacritics glued onto adjacent English words.
#[cfg(any(target_os = "windows", test))]
pub(super) fn filter_en_boxes_overlapping_cjk(
    en_boxes: Vec<OcrBox>,
    cjk_boxes: &[OcrBox],
) -> Vec<OcrBox> {
    if cjk_boxes.is_empty() {
        return en_boxes;
    }
    en_boxes
        .into_iter()
        .filter(|eb| {
            !cjk_boxes.iter().any(|cb| {
                let y_top = eb.y.max(cb.y);
                let y_bot = (eb.y + eb.h).min(cb.y + cb.h);
                let y_ov = (y_bot - y_top).max(0);
                let min_h = eb.h.min(cb.h).max(1);
                if y_ov * 5 < min_h * 2 {
                    return false;
                }
                let x_left = eb.x.max(cb.x);
                let x_right = (eb.x + eb.w).min(cb.x + cb.w);
                let x_ov = (x_right - x_left).max(0);
                let min_w = eb.w.min(cb.w).max(1);
                // Require meaningful horizontal overlap (>= 25% of narrower box) so a clean
                // English word tightly touching CJK by 1-2px is not discarded, while CJK
                // hallucinations glued onto English ("Forbric0F") are still dropped.
                x_ov >= 2 && (x_ov * 4 >= min_w || (eb.w <= 16 && x_ov >= 3))
            })
        })
        .collect()
}

pub(super) struct RefinedWord {
    pub word: String,
    pub x_range: (i32, i32),
}

/// True when `text` is a single pure-ASCII alphabetic token whose sole camelCase boundary
/// comes from an internal uppercase `'I'` followed by a lowercase letter (e.g. `"DownIoad"`,
/// where OCR confused lowercase `'l'` for uppercase `'I'`). Does not match `"userID"` or `"HTTPServer"`.
#[cfg(any(target_os = "windows", test))]
pub(super) fn has_suspicious_internal_i(text: &str) -> bool {
    let chars: Vec<char> = text.trim().chars().collect();
    if chars.len() < 5 || !chars.iter().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    let mut split_indices = Vec::new();
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let cur = chars[i];
        let next = chars.get(i + 1).copied();
        let boundary = (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
            || (prev.is_ascii_uppercase()
                && cur.is_ascii_uppercase()
                && next.map(|n| n.is_ascii_lowercase()).unwrap_or(false));
        if boundary {
            split_indices.push(i);
        }
    }
    if split_indices.len() != 1 {
        return false;
    }
    let idx = split_indices[0];
    chars[idx] == 'I'
        && chars.get(idx + 1).map(|c| c.is_ascii_lowercase()).unwrap_or(false)
}

/// True when an ASCII token flanked by CJK contains OCR digit confusion:
/// - embedded digit(s) between ASCII letters (e.g. `"Down10ad"`), or
/// - a word of >= 4 ASCII letters followed by a single trailing digit (e.g. `"Download2"` where
///   adjacent `"文"` was swallowed). Preserves `"Windows11"`, `"H264"`, `"IPv6"`.
#[cfg(any(target_os = "windows", test))]
pub(super) fn has_embedded_digit_anomaly(text: &str) -> bool {
    let chars: Vec<char> = text.trim().chars().collect();
    if chars.len() < 4 || !chars.iter().all(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    let first_alpha = chars.iter().position(|c| c.is_ascii_alphabetic());
    let last_alpha = chars.iter().rposition(|c| c.is_ascii_alphabetic());
    if let (Some(fa), Some(la)) = (first_alpha, last_alpha) {
        if chars[fa..=la].iter().any(|c| c.is_ascii_digit()) {
            // Embedded digit between letters (e.g. "Down10ad")
            return true;
        }
        // Single trailing digit after >= 4 letters (e.g. "Download2")
        let trailing_digits = chars.len().saturating_sub(la + 1);
        let alpha_count = chars.iter().filter(|c| c.is_ascii_alphabetic()).count();
        if trailing_digits == 1 && alpha_count >= 4 {
            return true;
        }
    }
    false
}

fn sub_x_range(b: &OcrBox, total_chars: usize, s: usize, e: usize) -> (i32, i32) {
    let total = total_chars.max(1) as f32;
    let x0 = b.x + ((s as f32 / total) * b.w as f32).round() as i32;
    let x1 = b.x + ((e as f32 / total) * b.w as f32).round() as i32;
    (x0, x1.max(x0 + 1))
}

pub(super) fn refine_word_with_span(b: &OcrBox, rel_x: i32) -> RefinedWord {
    let full_range = (b.x, b.x + b.w.max(1));
    let chars: Vec<char> = b.text.chars().collect();
    if chars.is_empty() {
        return RefinedWord {
            word: String::new(),
            x_range: full_range,
        };
    }

    // 0. Mixed CJK + ASCII-Latin token (e.g. "点击Download下载", "学习C++编程"):
    //    segment into contiguous script runs and refine the exact run under rel_x.
    let has_cjk = chars.iter().any(|&c| is_cjk(c));
    let has_latin = chars.iter().any(|c| c.is_ascii_alphabetic());
    if has_cjk && has_latin {
        let mut runs: Vec<(usize, usize, bool)> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if is_cjk(chars[i]) {
                let start = i;
                while i < chars.len() && is_cjk(chars[i]) {
                    i += 1;
                }
                runs.push((start, i, true));
            } else if let Some(end) = match_tech_token_at(&chars, i) {
                runs.push((i, end, false));
                i = end;
            } else if chars[i].is_ascii_alphanumeric() {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '_' | '-' | '.' | '\''))
                {
                    i += 1;
                }
                runs.push((start, i, false));
            } else {
                i += 1;
            }
        }
        if !runs.is_empty() {
            let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
            let target_idx = (ratio * chars.len() as f32) as usize;
            if is_cjk_punct_char(chars[target_idx]) {
                return RefinedWord {
                    word: String::new(),
                    x_range: full_range,
                };
            }
            if let Some(&(s, e, _)) = runs
                .iter()
                .find(|&&(s, e, _)| target_idx >= s && target_idx < e)
                .or_else(|| {
                    runs.iter().min_by_key(|&&(s, e, _)| {
                        let mid = (s + e) / 2;
                        mid.abs_diff(target_idx)
                    })
                })
            {
                let sub_text: String = chars[s..e].iter().collect();
                let (sx0, sx1) = sub_x_range(b, chars.len(), s, e);
                let sub_box = OcrBox {
                    text: sub_text,
                    x: sx0,
                    y: b.y,
                    w: (sx1 - sx0).max(1),
                    h: b.h,
                };
                return refine_word_with_span(&sub_box, rel_x);
            }
        }
    }

    // 1. Multi-char CJK box: segment the CJK run into words and pick the exact span under rel_x.
    if chars.len() > 2 && has_cjk && !has_latin {
        let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
        let idx = (ratio * chars.len() as f32) as usize;
        if !is_cjk(chars[idx]) {
            return RefinedWord {
                word: String::new(),
                x_range: full_range,
            };
        }
        let spans = cjk_seg::segment_cjk_spans(&b.text);
        if !spans.is_empty() {
            if let Some(&(s, e)) = spans
                .iter()
                .find(|&&(s, e)| idx >= s && idx < e)
                .or_else(|| spans.iter().min_by_key(|&&(s, e)| ((s + e) / 2).abs_diff(idx)))
            {
                return RefinedWord {
                    word: chars[s..e].iter().collect(),
                    x_range: sub_x_range(b, chars.len(), s, e),
                };
            }
        }
    }
    // 2. Compound tokens like "README.md", "dismiss/crash", "hover_lookup",
    //    or multi-word OCR boxes: split on separators and pick the exact sub-word under rel_x,
    //    then recursively split camelCase (e.g. "getUserName_v2" -> "getUserName" -> "User").
    //    Keep natural lowercase hyphenated compounds (e.g. "well-known", "re-enter") intact.
    let is_natural_hyphen = chars.contains(&'-')
        && !chars.iter().any(|&c| {
            c.is_whitespace()
                || matches!(c, '.' | '/' | '\\' | '_' | ':' | ';' | ',' | '(' | ')' | '[' | ']')
        })
        && {
            let parts: Vec<&str> = b.text.split('-').collect();
            parts.len() == 2
                && parts
                    .iter()
                    .all(|p| p.len() >= 2 && p.chars().all(|c| c.is_ascii_lowercase()))
        };
    let is_sep = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '/' | '\\' | '_' | ':' | ';' | ',' | '(' | ')' | '[' | ']'
            )
            || (c == '-' && !is_natural_hyphen)
    };
    if preserve_tech_token(&b.text).is_none() && chars.iter().any(|&c| is_sep(c)) {
        let mut segs: Vec<(usize, usize, String)> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if let Some(end) = match_tech_token_at(&chars, i) {
                let s: String = chars[i..end].iter().collect();
                segs.push((i, end, s));
                i = end;
                continue;
            }
            if is_sep(chars[i]) {
                i += 1;
                continue;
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
            if let Some(&(s, e, ref hit)) = segs
                .iter()
                .find(|(s, e, _)| target_idx >= *s && target_idx < *e)
                .or_else(|| {
                    segs.iter().min_by_key(|(s, e, _)| {
                        let mid = (*s + *e) / 2;
                        mid.abs_diff(target_idx)
                    })
                })
            {
                let (sx0, sx1) = sub_x_range(b, chars.len(), s, e);
                let sub_box = OcrBox {
                    text: hit.clone(),
                    x: sx0,
                    y: b.y,
                    w: (sx1 - sx0).max(1),
                    h: b.h,
                };
                return refine_word_with_span(&sub_box, rel_x);
            }
        }
    }
    // 3. camelCase / PascalCase / AcronymTitle identifiers (e.g. "hoverLookupDelay", "HTTPServer"):
    //    pick the exact sub-word under rel_x and return its proportional sub-span so a split
    //    sub-word never falsely inherits the full parent width in spatial coverage voting.
    let has_camel_boundary = chars
        .windows(2)
        .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
        || chars.windows(3).any(|w| {
            w[0].is_ascii_uppercase() && w[1].is_ascii_uppercase() && w[2].is_ascii_lowercase()
        });
    if chars.len() >= 5 && chars.iter().all(|c| c.is_ascii_alphanumeric()) && has_camel_boundary {
        let mut segs: Vec<(usize, usize, String)> = Vec::new();
        let mut start = 0usize;
        for i in 1..chars.len() {
            let prev = chars[i - 1];
            let cur = chars[i];
            let next = chars.get(i + 1).copied();
            let boundary = (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
                || (prev.is_ascii_uppercase()
                    && cur.is_ascii_uppercase()
                    && next.map(|n| n.is_ascii_lowercase()).unwrap_or(false));
            if boundary && i > start {
                let s: String = chars[start..i].iter().collect();
                if s.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2 {
                    segs.push((start, i, s));
                }
                start = i;
            }
        }
        if chars.len() > start {
            let s: String = chars[start..].iter().collect();
            if s.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2 {
                segs.push((start, chars.len(), s));
            }
        }
        if segs.len() >= 2 {
            let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
            let target_idx = (ratio * chars.len() as f32) as usize;
            if let Some(&(s, e, ref hit)) = segs
                .iter()
                .find(|(s, e, _)| target_idx >= *s && target_idx < *e)
                .or_else(|| {
                    segs.iter().min_by_key(|(s, e, _)| {
                        let mid = (*s + *e) / 2;
                        mid.abs_diff(target_idx)
                    })
                })
            {
                return RefinedWord {
                    word: hit.clone(),
                    x_range: sub_x_range(b, chars.len(), s, e),
                };
            }
        }
    }
    RefinedWord {
        word: b.text.clone(),
        x_range: full_range,
    }
}

pub(super) fn refine_word(b: &OcrBox, rel_x: i32) -> String {
    refine_word_with_span(b, rel_x).word
}

pub(super) fn is_strong_hit(word: &str) -> bool {
    if word.chars().any(is_cjk) {
        return true;
    }
    if is_known_tech_token(word) || preserve_tech_token(word).is_some() {
        return true;
    }
    word.chars().filter(|c| c.is_alphabetic()).count() >= 2
}
