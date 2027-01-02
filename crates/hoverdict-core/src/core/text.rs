use regex::Regex;
use std::sync::LazyLock;

/// Safely truncate a UTF-8 string to at most `max_chars` Unicode scalar values
/// without ever slicing in the middle of a multi-byte character.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Remove invisible / object-replacement artifacts (e.g. U+FFFC `￼` from inline web icons
/// or rich-text embeds, BOM, zero-width spaces, soft hyphens) from extracted text.
pub fn sanitize_extracted_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\u{FFFC}' | '\u{FFFD}' | '\u{FEFF}' | '\u{200B}' | '\u{200C}' | '\u{200D}'
            | '\u{2060}' | '\u{00AD}' => continue,
            '\u{00A0}' => out.push(' '),
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => continue,
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// True for CJK ideographs, Hiragana/Katakana, and Hangul syllables (excludes CJK punctuation).
pub fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

/// Common Chinese grammatical particles used as natural segmentation split boundaries.
pub fn is_cjk_split_particle(c: char) -> bool {
    matches!(
        c,
        '的' | '了' | '在' | '是' | '和' | '与' | '或' | '将' | '把' | '被' | '给' | '对' | '从'
            | '向' | '为' | '以' | '而' | '并' | '且' | '但' | '则' | '也' | '都' | '就' | '着'
            | '过' | '于' | '之'
    )
}

fn is_cjk(ch: char) -> bool {
    let cp = ch as u32;
    is_cjk_ideograph(ch)
        || (0x3000..=0x303F).contains(&cp)
        || (0xFF00..=0xFFEF).contains(&cp)
}

/// Remove spurious hard line breaks commonly produced when copying from PDFs,
/// while preserving paragraph blank lines (`\n\n`) and bullet/numbered list items.
pub fn remove_pdf_line_breaks(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    if lines.len() <= 1 {
        return normalized;
    }

    let mut out = String::with_capacity(normalized.len());
    let mut prev_blank = false;

    for raw_line in &lines {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !out.is_empty() && !prev_blank {
                out.push_str("\n\n");
            }
            prev_blank = true;
            continue;
        }
        if out.is_empty() || prev_blank {
            out.push_str(trimmed);
            prev_blank = false;
            continue;
        }

        // Preserve explicit bullet / numbered list lines
        let is_list_item = trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || trimmed.starts_with("• ")
            || trimmed.starts_with("· ")
            || {
                let mut chars = trimmed.chars().peekable();
                let mut digits = 0usize;
                while chars.peek().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    chars.next();
                    digits += 1;
                }
                digits > 0
                    && digits <= 3
                    && matches!(chars.next(), Some('.' | ')'))
                    && matches!(chars.next(), Some(' '))
            };

        if is_list_item {
            out.push('\n');
            out.push_str(trimmed);
            continue;
        }

        // Join hyphenated English line breaks: "transla-\ntion" -> "translation"
        if out.ends_with('-') {
            let before_hyphen = out[..out.len() - 1].chars().last();
            let next_first = trimmed.chars().next();
            if before_hyphen.map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
                && next_first.map(|c| c.is_ascii_lowercase()).unwrap_or(false)
            {
                out.pop();
                out.push_str(trimmed);
                continue;
            }
        }

        let prev_last = out.chars().last();
        let next_first = trimmed.chars().next();
        let cjk_join = prev_last.map(is_cjk).unwrap_or(false)
            && next_first.map(is_cjk).unwrap_or(false);
        if !cjk_join {
            out.push(' ');
        }
        out.push_str(trimmed);
    }

    out.trim().to_string()
}

/// Split a single code identifier (`camelCase`, `PascalCase`, `snake_case`, `kebab-case`,
/// `SCREAMING_SNAKE`) into space-separated words for cleaner translation.
/// Returns `None` if `text` is not a splittable identifier.
pub fn split_code_identifier(text: &str) -> Option<String> {
    let s = text.trim();
    if s.len() < 3 || s.len() > 96 || s.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    // Skip URLs/numbers/pure punctuation
    if !s.chars().any(|c| c.is_ascii_alphabetic()) {
        return None;
    }

    let has_sep = s.contains('_') || s.contains('-');
    let chars: Vec<char> = s.chars().collect();
    let mut has_camel = false;
    for w in chars.windows(2) {
        if (w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
            || (w[0].is_ascii_alphabetic() && w[1].is_ascii_digit())
            || (w[0].is_ascii_digit() && w[1].is_ascii_alphabetic())
        {
            has_camel = true;
            break;
        }
    }
    if !has_sep && !has_camel {
        return None;
    }

    // Do not split ordinary hyphenated English words like "well-known" or "e-mail" unless
    // there are >= 2 hyphens or underscores or camelCase transitions.
    if !has_camel && !s.contains('_') && s.matches('-').count() == 1 {
        return None;
    }

    let mut out = String::with_capacity(s.len() + 8);
    for i in 0..chars.len() {
        let c = chars[i];
        if c == '_' || c == '-' {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            continue;
        }
        if i > 0 && !out.is_empty() && !out.ends_with(' ') {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let boundary = (prev.is_ascii_lowercase() && c.is_ascii_uppercase())
                || (prev.is_ascii_uppercase()
                    && c.is_ascii_uppercase()
                    && next.map(|n| n.is_ascii_lowercase()).unwrap_or(false))
                || (prev.is_ascii_alphabetic() && c.is_ascii_digit())
                || (prev.is_ascii_digit() && c.is_ascii_alphabetic());
            if boundary {
                out.push(' ');
            }
        }
        out.push(c);
    }
    let cleaned = out.trim().to_string();
    // Do not split single-letter lowercase prefix brand/proper words like
    // "iPhone", "iPad", "iMac", "iOS", "eBay", "eBook".
    if !has_sep {
        let parts: Vec<&str> = cleaned.split(' ').collect();
        if parts.len() == 2
            && parts[0].len() == 1
            && parts[0].bytes().all(|b| b.is_ascii_lowercase())
        {
            return None;
        }
    }
    if cleaned.contains(' ') && cleaned != s {
        Some(cleaned)
    } else {
        None
    }
}

/// Exact technical identifiers containing punctuation that must stay intact through
/// OCR splitting, scoring, word/sentence routing, and selection cleanup.
pub fn is_known_tech_token(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "c++" | "c#" | "f#" | "g++" | ".net"
    )
}

/// Strip outer sentence/bracket punctuation without harming known technical identifiers
/// (`C++`, `C#`, `F#`, `g++`, `.NET`).
pub fn preserve_tech_token(raw: &str) -> Option<String> {
    let t = raw.trim().trim_matches([
        ' ', '\t', ',', ';', ':', '!', '?', '(', ')', '[', ']', '{', '}', '"', '\'', '，', '。',
        '；', '：', '！', '？', '、', '（', '）', '【', '】', '「', '」', '《', '》', '“', '”',
        '‘', '’',
    ]);
    let t = t.trim_end_matches('.');
    if is_known_tech_token(t) {
        return Some(t.to_string());
    }
    None
}

/// Heuristic: returns true when `text` looks like a single word or short dictionary headword
/// rather than a multi-word sentence/paragraph.
pub fn is_single_word_query(text: &str) -> bool {
    let s = text.trim();
    if s.is_empty() || s.contains('\n') {
        return false;
    }
    if is_known_tech_token(s) {
        return true;
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    if words.len() > 2 {
        return false;
    }
    let char_count = s.chars().count();
    let has_cjk = s.chars().any(is_cjk);
    if has_cjk {
        char_count <= 4 && !s.chars().any(|c| matches!(c, '。' | '，' | '？' | '！' | '；'))
    } else {
        words.len() == 1 && char_count <= 32 && !s.chars().any(|c| matches!(c, '.' | ',' | '?' | '!' | ';'))
    }
}

/// Standard RFC 4648 Base64 encoder.
pub fn encode_base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

static HTML_DEC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&#(\d+);").unwrap());
static HTML_HEX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)&#x([0-9a-f]+);").unwrap());

/// Decode common named and numeric HTML entities.
pub fn decode_html_entities(s: &str) -> String {
    let s = s
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");
    let s = HTML_DEC_RE.replace_all(&s, |caps: &regex::Captures| {
        caps.get(1)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| caps[0].to_string())
    });
    let s = HTML_HEX_RE.replace_all(&s, |caps: &regex::Captures| {
        caps.get(1)
            .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| caps[0].to_string())
    });
    s.replace('\u{00a0}', " ")
}

pub fn encode_query_component(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub fn levenshtein_ascii_ci(a: &str, b: &str) -> usize {
    let aa: Vec<u8> = a.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let bb: Vec<u8> = b.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let (m, n) = (aa.len(), bb.len());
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
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_handles_multibyte_cjk() {
        let s = "中文错误信息：接口调用频率超限，请稍后再试";
        assert_eq!(truncate_chars(s, 4), "中文错误");
        assert_eq!(truncate_chars(s, 100), s);
        assert_eq!(truncate_chars("", 10), "");
    }

    #[test]
    fn sanitize_strips_object_replacement_and_zwsp() {
        let raw = "  Hello\u{FFFC} world\u{200B}\u{00A0}test\u{FEFF}\u{00AD}  ";
        assert_eq!(sanitize_extracted_text(raw), "Hello world test");
        assert_eq!(sanitize_extracted_text("\u{FFFC}\u{FFFC}"), "");
    }

    #[test]
    fn pdf_line_break_removal_preserves_paragraphs_and_hyphens() {
        assert_eq!(
            remove_pdf_line_breaks("Hello world\nthis is a transla-\ntion test.\n\nSecond\nparagraph."),
            "Hello world this is a translation test.\n\nSecond paragraph."
        );
        assert_eq!(
            remove_pdf_line_breaks("这是一段被\n强制换行的\n中文文本"),
            "这是一段被强制换行的中文文本"
        );
    }

    #[test]
    fn code_identifier_splitting() {
        assert_eq!(
            split_code_identifier("hoverLookupDelayMs").as_deref(),
            Some("hover Lookup Delay Ms")
        );
        assert_eq!(
            split_code_identifier("HTTPServerConfig").as_deref(),
            Some("HTTP Server Config")
        );
        assert_eq!(
            split_code_identifier("auto_remove_line_breaks").as_deref(),
            Some("auto remove line breaks")
        );
        assert_eq!(split_code_identifier("well-known"), None);
        assert_eq!(split_code_identifier("iPhone"), None);
        assert_eq!(split_code_identifier("iPad"), None);
        assert_eq!(split_code_identifier("iOS"), None);
        assert_eq!(split_code_identifier("eBay"), None);
        assert_eq!(split_code_identifier("hello"), None);
        assert_eq!(split_code_identifier("hello world"), None);
    }

    #[test]
    fn single_word_detection() {
        assert!(is_single_word_query("serendipity"));
        assert!(is_single_word_query("苹果"));
        assert!(!is_single_word_query("Hello world, how are you?"));
        assert!(!is_single_word_query("今天天气真不错。"));
    }
}
