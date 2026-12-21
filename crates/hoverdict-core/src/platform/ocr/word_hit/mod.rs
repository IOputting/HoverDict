//! OCR token normalization, mixed-script box splitting, and cursor word refinement.

mod hit;
mod vote;

#[cfg(test)]
pub(super) use hit::{hit_test, merge_tight_fragments};
#[cfg(any(target_os = "windows", test))]
pub(super) use hit::hit_test_below_icon;
pub(super) use hit::hit_test_candidate;
pub(super) use vote::{has_consensus_early_return, select_best_candidate, HitCandidate};

const PUNCT_STRIP: &[char] = &[
    ' ', '\t', '\r', '\n', '.', ',', ';', ':', '!', '?', '"', '\'', '(', ')', '[', ']', '{', '}',
    '<', '>', '«', '»', '‹', '›', '“', '”', '‘', '’', '/', '\\', '|', '`', '~', '@', '#', '$', '%',
    '^', '&', '*', '+', '=', '—', '–', '-', '_', '•', '·', '‧', '∙', '°', '¬', '¦', '§', '¨', '…',
    '™', '®', '©', '†', '‡', '→', '←', '↑', '↓', '▾', '▸', '▶', '▼', '★', '☆', '✓', '✔', '✕', '✖',
    '×', '≡', '「', '」', '『', '』', '【', '】', '《', '》', '、', '，', '。', '；', '：', '！', '？',
];

/// Clean OCR noise characters (e.g. `æ`, `•`, `#`, `_`) that frequently stick to English words
/// when an OCR engine misreads wallpaper texture or drop-shadows next to glyphs.
pub(super) fn clean_word_token(raw: &str) -> String {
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
    if is_cjk(ch) { 16 } else { 10 }
}

/// Split OCR boxes that mix CJK and ASCII-Latin characters without spaces
/// (e.g. "点击Download下载" or "rt你") into separate script-pure boxes with proportional
/// horizontal bounds, so fragment merging and CJK-overlap filtering operate accurately.
pub(super) fn split_mixed_script_boxes(boxes: &[OcrBox]) -> Vec<OcrBox> {
    let mut out = Vec::with_capacity(boxes.len());
    for b in boxes {
        let chars: Vec<char> = b.text.chars().collect();
        let has_cjk = chars.iter().any(|&c| is_cjk(c));
        let has_latin = chars.iter().any(|c| c.is_ascii_alphabetic());
        if !(has_cjk && has_latin) {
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
        let mut i = 0;
        let mut pushed_any = false;
        while i < chars.len() {
            if is_cjk(chars[i]) {
                let start = i;
                while i < chars.len() && is_cjk(chars[i]) {
                    i += 1;
                }
                let sub_text: String = chars[start..i].iter().collect();
                let sx = b.x + ((prefix_w[start] as f32 / total_w) * b.w as f32).round() as i32;
                let ex = b.x + ((prefix_w[i] as f32 / total_w) * b.w as f32).round() as i32;
                out.push(OcrBox {
                    text: sub_text,
                    x: sx,
                    y: b.y,
                    w: (ex - sx).max(1),
                    h: b.h,
                });
                pushed_any = true;
            } else if chars[i].is_ascii_alphanumeric() {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '_' | '-' | '.' | '\''))
                {
                    i += 1;
                }
                let sub_text: String = chars[start..i].iter().collect();
                let sx = b.x + ((prefix_w[start] as f32 / total_w) * b.w as f32).round() as i32;
                let ex = b.x + ((prefix_w[i] as f32 / total_w) * b.w as f32).round() as i32;
                out.push(OcrBox {
                    text: sub_text,
                    x: sx,
                    y: b.y,
                    w: (ex - sx).max(1),
                    h: b.h,
                });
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
                x_ov >= 2
            })
        })
        .collect()
}

pub(super) fn refine_word(b: &OcrBox, rel_x: i32) -> String {
    let chars: Vec<char> = b.text.chars().collect();
    if chars.is_empty() {
        return String::new();
    }

    // 0. Mixed CJK + ASCII-Latin token (e.g. "点击Download下载", "打开Settings页面"):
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
                let total_len = chars.len().max(1) as f32;
                let sub_x = b.x + ((s as f32 / total_len) * b.w as f32).round() as i32;
                let sub_w = ((((e - s) as f32 / total_len) * b.w as f32).round() as i32).max(1);
                let sub_box = OcrBox {
                    text: sub_text,
                    x: sub_x,
                    y: b.y,
                    w: sub_w,
                    h: b.h,
                };
                return refine_word(&sub_box, rel_x);
            }
        }
    }

    // 1. Long CJK phrase: pick 3-4 chars centered around cursor
    if chars.len() > 5 && has_cjk {
        let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
        let idx = (ratio * chars.len() as f32) as usize;
        let start = idx.saturating_sub(1);
        let end = (start + 4).min(chars.len());
        return chars[start..end].iter().collect();
    }
    // 2. Compound tokens like "README.md", "dismiss/crash", "hover_lookup", "foo-bar",
    //    or multi-word OCR boxes: split on separators and pick the exact sub-word under rel_x.
    let is_sep = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '/' | '\\' | '_' | '-' | ':' | ';' | ',' | '(' | ')' | '[' | ']'
            )
    };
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
    // 3. camelCase / PascalCase code identifiers (e.g. "hoverLookupDelay"):
    //    pick the exact sub-word under rel_x so hovering over code hits the right word.
    if chars.len() >= 5
        && chars.iter().all(|c| c.is_ascii_alphanumeric())
        && chars
            .windows(2)
            .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
    {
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

pub(super) fn is_strong_hit(word: &str) -> bool {
    if word.chars().any(is_cjk) {
        return true;
    }
    word.chars().filter(|c| c.is_alphabetic()).count() >= 2
}
