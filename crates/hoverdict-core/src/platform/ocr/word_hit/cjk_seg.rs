//! Line-level CJK word segmentation for hover OCR pointer-to-word mapping.
//! Uses native Windows `Windows.Data.Text.WordsSegmenter("zh-Hans")` on Windows 10/11,
//! with a clean cross-platform fallback for Linux, macOS, and unit tests.

use super::is_cjk;

/// Segment a contiguous CJK string into non-overlapping `(start_char, end_char)` spans
/// covering `0..text.chars().count()`.
pub(super) fn segment_cjk_spans(text: &str) -> Vec<(usize, usize)> {
    let char_len = text.chars().count();
    if char_len == 0 {
        return Vec::new();
    }
    if char_len <= 2 {
        return vec![(0, char_len)];
    }

    #[cfg(target_os = "windows")]
    if let Some(spans) = segment_windows_native(text, char_len) {
        if !spans.is_empty() {
            return spans;
        }
    }

    segment_cjk_fallback(text)
}

#[cfg(target_os = "windows")]
fn segment_windows_native(text: &str, char_len: usize) -> Option<Vec<(usize, usize)>> {
    use std::sync::OnceLock;
    use windows::core::HSTRING;
    use windows::Data::Text::WordsSegmenter;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    struct SyncSegmenter(WordsSegmenter);
    // WinRT WordsSegmenter is agile/free-threaded when initialized in MTA.
    unsafe impl Send for SyncSegmenter {}
    unsafe impl Sync for SyncSegmenter {}

    static SEG: OnceLock<Option<SyncSegmenter>> = OnceLock::new();
    let seg = SEG
        .get_or_init(|| {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let seg = WordsSegmenter::CreateWithLanguage(&HSTRING::from("zh-Hans")).ok()?;
            // Verify the system actually has the zh-Hans word-breaker dictionary installed;
            // English-only Windows installs succeed CreateWithLanguage but silently degrade
            // to char-by-char splitting.
            let probe = seg.GetTokens(&HSTRING::from("机器学习")).ok()?;
            let has_dict = (0..probe.Size().unwrap_or(0)).any(|i| {
                probe
                    .GetAt(i)
                    .ok()
                    .and_then(|t| t.SourceTextSegment().ok())
                    .map(|s| s.Length >= 2)
                    .unwrap_or(false)
            });
            if has_dict {
                Some(SyncSegmenter(seg))
            } else {
                None
            }
        })
        .as_ref()?;

    // Build UTF-16 code-unit offset -> char index lookup table.
    let mut utf16_to_char: Vec<usize> = Vec::new();
    for (ci, ch) in text.chars().enumerate() {
        for _ in 0..ch.len_utf16() {
            utf16_to_char.push(ci);
        }
    }
    utf16_to_char.push(char_len);

    let tokens = seg.0.GetTokens(&HSTRING::from(text)).ok()?;
    let n = tokens.Size().ok()?;
    let mut spans = Vec::with_capacity(n as usize);
    for i in 0..n {
        let Ok(tok) = tokens.GetAt(i) else { continue };
        let Ok(seg_info) = tok.SourceTextSegment() else {
            continue;
        };
        let u16_start = seg_info.StartPosition as usize;
        let u16_end = u16_start.saturating_add(seg_info.Length as usize);
        if u16_start >= utf16_to_char.len() {
            continue;
        }
        let s = utf16_to_char[u16_start];
        let e = utf16_to_char[u16_end.min(utf16_to_char.len() - 1)];
        if e > s {
            spans.push((s, e));
        }
    }
    if spans.is_empty() {
        None
    } else {
        Some(spans)
    }
}

fn is_cjk_particle(c: char) -> bool {
    matches!(
        c,
        '的' | '了' | '在' | '是' | '和' | '与' | '或' | '将' | '把' | '被' | '给' | '对' | '从'
            | '向' | '为' | '以' | '而' | '并' | '且' | '但' | '则' | '也' | '都' | '就' | '着'
            | '过' | '于' | '之'
    )
}

/// Deterministic cross-platform CJK word segmenter fallback:
/// splits on grammatical particles and partitions contiguous runs into natural 2-3 char words
/// (e.g. 4 -> 2+2, 6 -> 2+2+2, 7 -> 2+2+3, 8 -> 2+2+2+2).
pub(super) fn segment_cjk_fallback(text: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut run_start = 0usize;

    let push_run = |start: usize, end: usize, out: &mut Vec<(usize, usize)>| {
        let mut i = start;
        while i < end {
            let rem = end - i;
            let step = if rem <= 3 { rem } else { 2 };
            out.push((i, i + step));
            i += step;
        }
    };

    for (idx, &ch) in chars.iter().enumerate() {
        if !is_cjk(ch) {
            if idx > run_start {
                push_run(run_start, idx, &mut spans);
            }
            spans.push((idx, idx + 1));
            run_start = idx + 1;
        } else if is_cjk_particle(ch) && idx.saturating_sub(run_start) >= 2 {
            push_run(run_start, idx, &mut spans);
            spans.push((idx, idx + 1));
            run_start = idx + 1;
        }
    }
    if chars.len() > run_start {
        push_run(run_start, chars.len(), &mut spans);
    }
    spans
}
