/// Safely truncate a UTF-8 string to at most `max_chars` Unicode scalar values
/// without ever slicing in the middle of a multi-byte character.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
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
}
