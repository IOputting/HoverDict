use std::borrow::Cow;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::word_hit::{clean_word_token, is_cjk, OcrBox};
use super::OcrBlock;

const TESSERACT_HOVER_TIMEOUT: Duration = Duration::from_millis(2500);
const TESSERACT_REGION_TIMEOUT: Duration = Duration::from_millis(15000);

#[derive(Debug, Clone)]
pub(super) enum TesseractError {
    NotInstalled,
    SpawnFailed(String),
    Cancelled,
    TimedOut,
    Failed(String),
}

impl TesseractError {
    pub(super) fn user_message(&self) -> String {
        match self {
            Self::NotInstalled => "未检测到 tesseract-ocr，请先安装 tesseract-ocr".into(),
            Self::SpawnFailed(e) => format!("无法启动 Tesseract OCR：{e}"),
            Self::Cancelled => "已取消".into(),
            Self::TimedOut => "Tesseract OCR 识别超时，请尝试缩小截屏区域".into(),
            Self::Failed(detail) if !detail.is_empty() => {
                format!("Tesseract OCR 执行失败：{detail}")
            }
            Self::Failed(_) => "Tesseract OCR 执行失败，请检查语言包配置".into(),
        }
    }
}
pub(super) fn tesseract_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let mut cmd = Command::new("tesseract");
        cmd.arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.status().map(|s| s.success()).unwrap_or(false)
    })
}

pub(super) fn tesseract_default_lang() -> &'static str {
    static LANG: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    LANG.get_or_init(|| {
        let mut cmd = Command::new("tesseract");
        cmd.arg("--list-langs")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        if let Ok(out) = cmd.output() {
            let txt = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let has_chi = txt.lines().any(|l| l.trim() == "chi_sim");
            let has_eng = txt.lines().any(|l| l.trim() == "eng");
            if has_chi && has_eng {
                return "chi_sim+eng";
            } else if has_chi {
                return "chi_sim";
            }
        }
        "eng"
    })
}

pub(super) fn run_tesseract_lang_timeout_res(
    img_bytes: Cow<'_, [u8]>,
    lang: &str,
    psm: &str,
    tsv: bool,
    timeout: Duration,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, TesseractError> {
    if is_cancelled() {
        return Err(TesseractError::Cancelled);
    }
    if !tesseract_available() {
        return Err(TesseractError::NotInstalled);
    }
    let mut args = vec!["stdin", "stdout", "-l", lang, "--psm", psm, "--dpi", "300"];
    if tsv {
        args.push("tsv");
    }
    let mut cmd = Command::new("tesseract");
    // OpenMP thread contention makes Tesseract 5 noticeably slower on screen-sized images;
    // OMP_THREAD_LIMIT=1 cuts latency by ~35-40% with identical recognition output.
    cmd.args(&args)
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let deadline = Instant::now() + timeout;
    let mut child = cmd
        .spawn()
        .map_err(|e| TesseractError::SpawnFailed(e.to_string()))?;
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout {
            let _ = out.read_to_end(&mut buf);
        }
        buf
    });
    let stderr = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(err) = stderr {
            let _ = err.take(4096).read_to_end(&mut buf);
        }
        buf
    });
    let stdin = child.stdin.take();
    let payload: Vec<u8> = img_bytes.into_owned();
    let writer = std::thread::spawn(move || {
        if let Some(mut s) = stdin {
            let _ = s.write_all(&payload);
        }
    });
    let mut timed_out = false;
    let mut cancelled = false;
    let status = loop {
        if is_cancelled() {
            cancelled = true;
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let _ = writer.join();
    let buf = reader.join().unwrap_or_default();
    let err_buf = err_reader.join().unwrap_or_default();
    if cancelled {
        return Err(TesseractError::Cancelled);
    }
    if timed_out {
        crate::core::log::warn(
            "ocr",
            &format!("tesseract timed out after {}ms (lang={lang} psm={psm})", timeout.as_millis()),
        );
        return Err(TesseractError::TimedOut);
    }
    if status.map(|s| s.success()).unwrap_or(false) {
        Ok(String::from_utf8_lossy(&buf).to_string())
    } else {
        let err_msg = String::from_utf8_lossy(&err_buf)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("Warning:"))
            .take(2)
            .collect::<Vec<_>>()
            .join("; ");
        crate::core::log::warn(
            "ocr",
            &format!("tesseract failed (lang={lang} psm={psm}): {err_msg}"),
        );
        Err(TesseractError::Failed(err_msg))
    }
}

pub(super) fn run_hover_tsv(
    image: &[u8],
    lang: &str,
    psm: &str,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    run_tesseract_lang_timeout_res(
        Cow::Borrowed(image),
        lang,
        psm,
        true,
        TESSERACT_HOVER_TIMEOUT,
        is_cancelled,
    )
    .ok()
}

pub(super) fn run_tesseract_region_res(
    png_bytes: &[u8],
    psm: &str,
    tsv: bool,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, TesseractError> {
    run_tesseract_lang_timeout_res(
        Cow::Borrowed(png_bytes),
        tesseract_default_lang(),
        psm,
        tsv,
        TESSERACT_REGION_TIMEOUT,
        is_cancelled,
    )
}

pub(super) fn parse_tsv(tsv: &str, scale: i32, pad: i32, min_conf: f32) -> Vec<OcrBox> {
    let mut boxes = Vec::new();
    for line in tsv.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 12 {
            continue;
        }
        let conf: f32 = cols[10].parse().unwrap_or(-1.0);
        if conf < min_conf {
            continue;
        }
        let raw_trimmed = cols[11].trim();
        if raw_trimmed.is_empty() {
            continue;
        }
        let cleaned = clean_word_token(raw_trimmed);
        // Preserve standalone punctuation and CJK boxes with punctuation so cursor hit-testing
        // respects punctuation boundaries instead of snapping across them.
        let text = if cleaned.is_empty() || raw_trimmed.chars().any(is_cjk) {
            raw_trimmed.to_string()
        } else {
            cleaned
        };
        let raw_left: i32 = cols[6].parse().unwrap_or(0);
        let raw_top: i32 = cols[7].parse().unwrap_or(0);
        let width: i32 = cols[8].parse().unwrap_or(0);
        let height: i32 = cols[9].parse().unwrap_or(0);
        if width <= 0 || height <= 0 {
            continue;
        }
        let sc = scale.max(1) as f32;
        let left = (raw_left - pad).max(0);
        let top = (raw_top - pad).max(0);
        let right = (raw_left + width - pad).max(left + 1);
        let bottom = (raw_top + height - pad).max(top + 1);
        let bx = (left as f32 / sc).floor() as i32;
        let by = (top as f32 / sc).floor() as i32;
        let bx2 = (right as f32 / sc).ceil() as i32;
        let by2 = (bottom as f32 / sc).ceil() as i32;
        let rw = (bx2 - bx).max(1);
        let rh = (by2 - by).max(1);
        if rh > 160 {
            continue;
        }
        boxes.push(OcrBox {
            text,
            x: bx,
            y: by,
            w: rw,
            h: rh,
        });
    }
    boxes
}

pub(super) fn parse_tsv_lines(tsv: &str, scale: f32, pad: i32) -> Vec<OcrBlock> {
    use std::collections::BTreeMap;
    struct WordSpan {
        text: String,
        conf: f32,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    }
    let has_cjk = |s: &str| s.chars().any(super::word_hit::is_cjk);
    let mut lines: BTreeMap<(i32, i32, i32), Vec<WordSpan>> = BTreeMap::new();
    for line in tsv.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 12 {
            continue;
        }
        let conf: f32 = cols[10].parse().unwrap_or(-1.0);
        let text = cols[11].trim();
        if text.is_empty() {
            continue;
        }
        // Reject very low-confidence noise (especially photo/icon artifacts)
        let min_c = if has_cjk(text) { 18.0 } else { 25.0 };
        if conf < min_c {
            continue;
        }
        let blk: i32 = cols[2].parse().unwrap_or(0);
        let par: i32 = cols[3].parse().unwrap_or(0);
        let ln: i32 = cols[4].parse().unwrap_or(0);
        let raw_left: i32 = cols[6].parse().unwrap_or(0);
        let raw_top: i32 = cols[7].parse().unwrap_or(0);
        let width: i32 = cols[8].parse().unwrap_or(0);
        let height: i32 = cols[9].parse().unwrap_or(0);
        if width <= 0 || height <= 0 {
            continue;
        }
        let left = (raw_left - pad).max(0);
        let top = (raw_top - pad).max(0);
        let right = (raw_left + width - pad).max(left + 1);
        let bottom = (raw_top + height - pad).max(top + 1);
        let x0 = (left as f32 / scale).floor() as i32;
        let y0 = (top as f32 / scale).floor() as i32;
        let x1 = (right as f32 / scale).ceil().max((x0 + 1) as f32) as i32;
        let y1 = (bottom as f32 / scale).ceil().max((y0 + 1) as f32) as i32;
        lines.entry((blk, par, ln)).or_default().push(WordSpan {
            text: text.to_string(),
            conf,
            x0,
            y0,
            x1,
            y1,
        });
    }

    let push_if_valid = |out: &mut Vec<OcrBlock>,
                         words: &[String],
                         conf_sum: f32,
                         bx0: i32,
                         by0: i32,
                         bx1: i32,
                         by1: i32| {
        if words.is_empty() {
            return;
        }
        let joined = words.join(" ");
        let avg_conf = conf_sum / (words.len() as f32);
        let alpha_cnt = joined.chars().filter(|c| c.is_alphabetic()).count();
        if alpha_cnt == 0 {
            return;
        }
        // Drop isolated 1-2 char low-confidence photo/icon artifacts (e.g. "Le", "a", "上" over photos)
        if words.len() == 1 && joined.chars().count() <= 2 && avg_conf < 58.0 {
            return;
        }
        let bw = (bx1 - bx0).max(1);
        let bh = (by1 - by0).max(1);
        if is_vertical_icon_column_artifact(&joined, bw, bh) {
            return;
        }
        out.push(OcrBlock {
            text: joined,
            x: bx0,
            y: by0,
            w: bw,
            h: bh,
            line_count: 1,
            avg_line_h: bh,
        });
    };

    // Split any line that spans across a wide horizontal blank gap (e.g. two columns,
    // key-value tables, or side-by-side UI buttons) into independent OcrBlocks.
    let mut out = Vec::new();
    for mut words in lines.into_values() {
        words.sort_by_key(|w| w.x0);
        let mut cur_words: Vec<String> = Vec::new();
        let mut conf_sum = 0.0f32;
        let mut bx0 = 0i32;
        let mut by0 = 0i32;
        let mut bx1 = 0i32;
        let mut by1 = 0i32;
        for w in words {
            if cur_words.is_empty() {
                bx0 = w.x0;
                by0 = w.y0;
                bx1 = w.x1;
                by1 = w.y1;
                conf_sum = w.conf;
                cur_words.push(w.text);
                continue;
            }
            let cur_h = (by1 - by0).max(w.y1 - w.y0).max(12);
            let gap_x = w.x0 - bx1;
            let split_thresh = ((cur_h as f32) * 2.6).round() as i32;
            if gap_x > split_thresh.max(40) {
                push_if_valid(&mut out, &cur_words, conf_sum, bx0, by0, bx1, by1);
                cur_words.clear();
                bx0 = w.x0;
                by0 = w.y0;
                bx1 = w.x1;
                by1 = w.y1;
                conf_sum = w.conf;
                cur_words.push(w.text);
            } else {
                let glued = cur_words
                    .last_mut()
                    .map(|prev| {
                        if should_glue_intra_word_latin(prev, &w.text, gap_x) {
                            prev.push_str(&w.text);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                bx0 = bx0.min(w.x0);
                by0 = by0.min(w.y0);
                bx1 = bx1.max(w.x1);
                by1 = by1.max(w.y1);
                conf_sum += w.conf;
                if !glued {
                    cur_words.push(w.text);
                }
            }
        }
        push_if_valid(&mut out, &cur_words, conf_sum, bx0, by0, bx1, by1);
    }
    out
}

/// Detect an intra-word Latin kerning split emitted by Tesseract at high upscale factors
/// (e.g. `"Settin"` + `"gs"` with `gap_x <= 1px`), while never merging real two-word
/// English phrases (which have larger spaces or start with common standalone short words).
fn should_glue_intra_word_latin(prev: &str, next: &str, gap_x: i32) -> bool {
    if gap_x > 1 {
        return false;
    }
    if prev.len() < 2 || next.is_empty() || next.len() > 3 {
        return false;
    }
    let prev_ends_alpha = prev.chars().last().map(|c| c.is_ascii_alphabetic()).unwrap_or(false);
    let next_all_lower = next.chars().all(|c| c.is_ascii_lowercase());
    if !prev_ends_alpha || !next_all_lower {
        return false;
    }
    // Never merge if `next` is a common standalone English word.
    !matches!(
        next,
        "a" | "an"
            | "as"
            | "at"
            | "be"
            | "by"
            | "do"
            | "for"
            | "go"
            | "he"
            | "if"
            | "in"
            | "is"
            | "it"
            | "me"
            | "my"
            | "no"
            | "not"
            | "of"
            | "off"
            | "on"
            | "or"
            | "out"
            | "so"
            | "the"
            | "to"
            | "up"
            | "us"
            | "we"
    )
}

/// Detect tall narrow pseudo-text boxes emitted by Tesseract PSM 3 over vertical columns of
/// repeated UI icons/checkmarks (e.g. `(10, 9, 25, 406)` `"OO CO <<) << << <<"` in task lists).
/// Preserves vertical CJK text and normal words/code.
fn is_vertical_icon_column_artifact(text: &str, w: i32, h: i32) -> bool {
    if !(h >= 60 && w <= 48 && h > w * 3) {
        return false;
    }
    let has_cjk = text.chars().any(|c| {
        let cp = c as u32;
        (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0x3040..=0x30FF).contains(&cp)
    });
    if has_cjk {
        return false;
    }
    let has_real_word = text
        .split_whitespace()
        .any(|tok| tok.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 3);
    !has_real_word
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_icon_column_artifact_drops_checkmark_column_and_keeps_real_text() {
        assert!(is_vertical_icon_column_artifact("OO CO <<) << << <<", 25, 406));
        assert!(is_vertical_icon_column_artifact("O O O O", 20, 180));
        // Preserves vertical CJK text
        assert!(!is_vertical_icon_column_artifact("纵排中文标题", 24, 200));
        // Preserves normal horizontal text
        assert!(!is_vertical_icon_column_artifact("OO CO", 120, 22));
        // Preserves real English words
        assert!(!is_vertical_icon_column_artifact("Set up job", 25, 180));
    }

    #[test]
    fn intra_word_latin_glue_heals_settin_gs_without_merging_real_words() {
        assert!(should_glue_intra_word_latin("Settin", "gs", 0));
        assert!(should_glue_intra_word_latin("Settin", "gs", 1));
        assert!(!should_glue_intra_word_latin("Settin", "gs", 3));
        assert!(!should_glue_intra_word_latin("HoverDict", "OCR", 1));
        assert!(!should_glue_intra_word_latin("Save", "as", 1));
        assert!(!should_glue_intra_word_latin("Log", "in", 0));
    }
}


