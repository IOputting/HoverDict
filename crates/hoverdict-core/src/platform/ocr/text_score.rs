//! OCR text cleanup, language-engine readability scoring, and garbled-Latin detection.

use regex::Regex;

use super::word_hit::is_cjk;

pub(super) fn is_han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

/// Remove single horizontal spaces (` `, NBSP, ideographic space) adjacent to Chinese
/// full-width punctuation on lines containing Han characters, while preserving multi-space
/// runs, newlines, tabs, ASCII punctuation, Latin words, numbers, and non-Han lines.
pub(super) fn clean_cjk_punctuation_spaces(s: &str) -> String {
    const CJK_PUNCT: &str = "，。！？：；、（）【】《》“”‘’「」『』";
    if !s.chars().any(is_han) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    for line in s.split_inclusive('\n') {
        if !line.chars().any(is_han) {
            out.push_str(line);
            continue;
        }
        let mut prev: Option<char> = None;
        let mut it = line.chars().peekable();
        while let Some(c) = it.next() {
            let mut drop_space = false;
            if matches!(c, ' ' | '\u{a0}' | '\u{3000}') {
                if let (Some(a), Some(&b)) = (prev, it.peek()) {
                    let is_punct = |x: char| CJK_PUNCT.contains(x);
                    let glue = |x: char| is_han(x) || is_punct(x);
                    drop_space = glue(a) && glue(b) && (is_punct(a) || is_punct(b));
                }
            }
            if !drop_space {
                out.push(c);
            }
            prev = Some(c);
        }
    }
    out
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
    clean_cjk_punctuation_spaces(&cur).trim().to_string()
}

/// Heuristic readability score used to choose between language engines (e.g. `en-GB`
/// vs `zh-Hans-CN` on Windows) and between raw vs preprocessed OCR passes.
pub(super) fn score_ocr_text(text: &str) -> i32 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return i32::MIN / 4;
    }
    if crate::core::text::is_known_tech_token(trimmed) {
        return (trimmed.chars().count() as i32) * 2;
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
        if crate::core::text::preserve_tech_token(raw_tok).is_some() {
            continue;
        }
        let tok = raw_tok.trim_matches(['.', ',', '!', '?', ';', ':', '"', '\'', '(', ')', '[', ']']);
        if tok.is_empty() {
            continue;
        }
        let has_alpha = tok.chars().any(|c| c.is_ascii_alphabetic());
        let has_digit = tok.chars().any(|c| c.is_ascii_digit());
        let has_weird = tok.chars().any(|c| {
            ('\u{00c0}'..='\u{024f}').contains(&c)
                || matches!(
                    c,
                    '|' | ')' | '(' | ']' | '[' | '_' | '"' | '`' | '%' | '℃' | '《' | '》'
                )
        });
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

pub(super) fn looks_garbled_latin(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if crate::core::text::is_known_tech_token(trimmed) {
        return false;
    }
    let total = trimmed.chars().filter(|c| !c.is_whitespace()).count().max(1);
    let weird = trimmed
        .chars()
        .filter(|&c| {
            ('\u{00c0}'..='\u{024f}').contains(&c)
                || (!c.is_ascii_alphanumeric() && !is_cjk(c) && !c.is_whitespace())
        })
        .count();
    if weird * 4 >= total || score_ocr_text(trimmed) < (total as i32) {
        return true;
    }
    // Single-token OCR garbage checks (e.g. English OCR misreading adjacent CJK as
    // "Forbric0F" or "fié5modloaderiELiquidBounce%ßjJClQö70").
    if !trimmed.chars().any(|c| c.is_whitespace()) && !trimmed.chars().any(is_cjk) {
        let alpha_cnt = trimmed.chars().filter(|c| c.is_ascii_alphabetic()).count();
        let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
        let has_diacritic = trimmed.chars().any(|c| ('\u{00c0}'..='\u{024f}').contains(&c));
        if alpha_cnt >= 2 && weird >= 2 {
            return true;
        }
        if alpha_cnt >= 2 && has_diacritic && (has_digit || weird >= 2) {
            return true;
        }
        // Digit immediately followed by an uppercase ASCII letter inside a word (e.g. "Forbric0F")
        if alpha_cnt >= 3
            && has_digit
            && trimmed
                .as_bytes()
                .windows(2)
                .any(|w| w[0].is_ascii_digit() && w[1].is_ascii_uppercase())
        {
            return true;
        }
    }
    false
}
