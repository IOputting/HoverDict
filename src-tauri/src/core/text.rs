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
}
