use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::word_hit::{clean_word_token, OcrBox};
use super::OcrBlock;

const TESSERACT_TIMEOUT: Duration = Duration::from_millis(2500);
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
    *LANG.get_or_init(|| {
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

pub(super) fn run_tesseract_lang(png_bytes: &[u8], lang: &str, psm: &str, tsv: bool) -> Option<String> {
    if !tesseract_available() {
        return None;
    }
    let mut args = vec!["stdin", "stdout", "-l", lang, "--psm", psm, "--dpi", "300"];
    if tsv {
        args.push("tsv");
    }
    let mut cmd = Command::new("tesseract");
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout {
            let _ = out.read_to_end(&mut buf);
        }
        buf
    });
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(png_bytes);
    }
    let deadline = Instant::now() + TESSERACT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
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
    let buf = reader.join().unwrap_or_default();
    if status.map(|s| s.success()).unwrap_or(false) {
        Some(String::from_utf8_lossy(&buf).to_string())
    } else {
        None
    }
}

pub(super) fn run_tesseract(png_bytes: &[u8], psm: &str, tsv: bool) -> Option<String> {
    run_tesseract_lang(png_bytes, tesseract_default_lang(), psm, tsv)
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
        let text = clean_word_token(cols[11]);
        if text.is_empty() {
            continue;
        }
        let left: i32 = (cols[6].parse::<i32>().unwrap_or(0) - pad).max(0);
        let top: i32 = (cols[7].parse::<i32>().unwrap_or(0) - pad).max(0);
        let width: i32 = cols[8].parse().unwrap_or(0);
        let height: i32 = cols[9].parse().unwrap_or(0);
        if width <= 0 || height <= 0 {
            continue;
        }
        let rw = (width / scale).max(1);
        let rh = (height / scale).max(1);
        if rh > 140 {
            continue;
        }
        boxes.push(OcrBox {
            text: text.to_string(),
            x: left / scale,
            y: top / scale,
            w: rw,
            h: rh,
        });
    }
    boxes
}

pub(super) fn parse_tsv_lines(tsv: &str, scale: f32, pad: i32) -> Vec<OcrBlock> {
    use std::collections::BTreeMap;
    let mut lines: BTreeMap<(i32, i32, i32), (Vec<String>, i32, i32, i32, i32)> = BTreeMap::new();
    for line in tsv.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 12 {
            continue;
        }
        let conf: f32 = cols[10].parse().unwrap_or(-1.0);
        if conf < 15.0 {
            continue;
        }
        let text = cols[11].trim();
        if text.is_empty() {
            continue;
        }
        let blk: i32 = cols[2].parse().unwrap_or(0);
        let par: i32 = cols[3].parse().unwrap_or(0);
        let ln: i32 = cols[4].parse().unwrap_or(0);
        let left: i32 = (cols[6].parse::<i32>().unwrap_or(0) - pad).max(0);
        let top: i32 = (cols[7].parse::<i32>().unwrap_or(0) - pad).max(0);
        let width: i32 = cols[8].parse().unwrap_or(0);
        let height: i32 = cols[9].parse().unwrap_or(0);
        if width <= 0 || height <= 0 {
            continue;
        }
        let x0 = (left as f32 / scale).floor() as i32;
        let y0 = (top as f32 / scale).floor() as i32;
        let x1 = ((left + width) as f32 / scale).ceil() as i32;
        let y1 = ((top + height) as f32 / scale).ceil() as i32;
        let entry = lines
            .entry((blk, par, ln))
            .or_insert_with(|| (Vec::new(), x0, y0, x1, y1));
        entry.0.push(text.to_string());
        entry.1 = entry.1.min(x0);
        entry.2 = entry.2.min(y0);
        entry.3 = entry.3.max(x1);
        entry.4 = entry.4.max(y1);
    }
    lines
        .into_values()
        .map(|(words, x0, y0, x1, y1)| OcrBlock {
            text: words.join(" "),
            x: x0,
            y: y0,
            w: (x1 - x0).max(1),
            h: (y1 - y0).max(1),
        })
        .collect()
}


