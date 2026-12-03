//! Local Tesseract OCR: interactive area screenshot + fast dark-mode-aware hover word hit-test.

#[cfg(target_os = "linux")]
use futures_util::StreamExt;
use image::{imageops, DynamicImage, GrayImage, Luma, RgbImage};
use regex::Regex;
#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

#[cfg(target_os = "linux")]
use super::{desktop_env, is_wayland, which};

const PUNCT_STRIP: &[char] = &[
    ' ', '\t', '\r', '\n', '.', ',', ';', ':', '!', '?', '"', '\'', '(', ')', '[', ']', '{', '}',
    '<', '>', '«', '»', '“', '”', '‘', '’', '/', '\\', '|', '`', '~', '@', '#', '$', '%', '^',
    '&', '*', '+', '=', '—', '–', '-',
];

#[derive(Debug, Clone)]
struct OcrBox {
    text: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn preprocess_crop(rgb: &RgbImage, scale: u32) -> GrayImage {
    let mut gray = imageops::grayscale(rgb);
    let total: u64 = gray.pixels().map(|p| p.0[0] as u64).sum();
    let mean = total as f64 / (gray.width() as f64 * gray.height() as f64).max(1.0);
    if mean < 128.0 {
        imageops::invert(&mut gray);
    }
    // Simple contrast stretch
    let (mut min_v, mut max_v) = (255u8, 0u8);
    for p in gray.pixels() {
        min_v = min_v.min(p.0[0]);
        max_v = max_v.max(p.0[0]);
    }
    if max_v > min_v + 10 {
        let range = (max_v - min_v) as f32;
        for p in gray.pixels_mut() {
            let v = (((p.0[0].saturating_sub(min_v)) as f32 / range) * 255.0).clamp(0.0, 255.0);
            *p = Luma([v as u8]);
        }
    }
    if scale > 1 {
        imageops::resize(
            &gray,
            gray.width() * scale,
            gray.height() * scale,
            imageops::FilterType::Lanczos3,
        )
    } else {
        gray
    }
}

fn encode_png(gray: &GrayImage) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    let _ = DynamicImage::ImageLuma8(gray.clone()).write_to(&mut buf, image::ImageFormat::Png);
    buf.into_inner()
}

#[cfg(not(target_os = "linux"))]
fn encode_rgb_png_scaled(rgb: &RgbImage, scale: u32) -> (Vec<u8>, u32, u32) {
    let resized = if scale > 1 {
        imageops::resize(
            rgb,
            rgb.width() * scale,
            rgb.height() * scale,
            imageops::FilterType::Lanczos3,
        )
    } else {
        rgb.clone()
    };
    let (w, h) = (resized.width(), resized.height());
    let mut buf = Cursor::new(Vec::new());
    let _ = DynamicImage::ImageRgb8(resized).write_to(&mut buf, image::ImageFormat::Png);
    (buf.into_inner(), w, h)
}

fn run_tesseract(png_bytes: &[u8], psm: &str, tsv: bool) -> Option<String> {
    let mut args = vec!["stdin", "stdout", "-l", "chi_sim+eng", "--psm", psm];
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
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(png_bytes);
    }
    let out = child.wait_with_output().ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        None
    }
}

fn parse_tsv(tsv: &str, scale: i32) -> Vec<OcrBox> {
    let mut boxes = Vec::new();
    for line in tsv.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 12 {
            continue;
        }
        let conf: f32 = cols[10].parse().unwrap_or(-1.0);
        if conf < 15.0 {
            continue;
        }
        let text = cols[11].trim().trim_matches(PUNCT_STRIP);
        if text.is_empty() {
            continue;
        }
        let left: i32 = cols[6].parse().unwrap_or(0);
        let top: i32 = cols[7].parse().unwrap_or(0);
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

fn is_cjk(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FFF).contains(&cp) || (0x3040..=0x30FF).contains(&cp) || (0xAC00..=0xD7AF).contains(&cp)
}

fn refine_word(b: &OcrBox, rel_x: i32) -> String {
    let chars: Vec<char> = b.text.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    // 1. Long CJK phrase: pick 3-4 chars centered around cursor
    if chars.len() > 5 && chars.iter().any(|&c| is_cjk(c)) {
        let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
        let idx = (ratio * chars.len() as f32) as usize;
        let start = idx.saturating_sub(1);
        let end = (start + 4).min(chars.len());
        return chars[start..end].iter().collect();
    }
    // 2. Compound tokens like "README.md", "dismiss/crash", "hover_lookup", "foo-bar":
    //    split on separators and pick the exact sub-word under rel_x.
    let is_sep = |c: char| matches!(c, '.' | '/' | '\\' | '_' | '-' | ':' | ';' | ',' | '(' | ')' | '[' | ']');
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
    b.text.clone()
}

fn hit_test(boxes: &[OcrBox], rel_x: i32, rel_y: i32, tol: i32) -> Option<String> {
    let direct: Vec<&OcrBox> = boxes
        .iter()
        .filter(|b| {
            rel_x >= b.x - tol
                && rel_x <= b.x + b.w + tol
                && rel_y >= b.y - tol
                && rel_y <= b.y + b.h + tol
        })
        .collect();
    if let Some(best) = direct.into_iter().min_by_key(|b| {
        let dx = (b.x + b.w / 2 - rel_x) as i64;
        let dy = (b.y + b.h / 2 - rel_y) as i64;
        dx * dx + dy * dy
    }) {
        return Some(refine_word(best, rel_x));
    }

    let same_line: Vec<&OcrBox> = boxes
        .iter()
        .filter(|b| rel_y >= b.y - 10 && rel_y <= b.y + b.h + 10)
        .collect();
    if let Some(best) = same_line
        .into_iter()
        .min_by_key(|b| (rel_x - b.x).abs().min((rel_x - (b.x + b.w)).abs()))
    {
        let dx = (rel_x - best.x).abs().min((rel_x - (best.x + best.w)).abs());
        if dx <= 28 {
            return Some(refine_word(best, rel_x));
        }
    }
    None
}

pub fn ocr_word_at_crop(crop: &RgbImage, rel_x: i32, rel_y: i32) -> Option<String> {
    if crop.width() == 0 || crop.height() == 0 {
        return None;
    }

    // Windows / macOS: feed clean RGB image (2x Lanczos3) directly to native OCR
    // without Tesseract-style destructive grayscale/contrast stretching.
    #[cfg(target_os = "windows")]
    {
        let native_scale = 2u32;
        let (rgb_png, _, _) = encode_rgb_png_scaled(crop, native_scale);
        if let Some(boxes) = run_windows_ocr_boxes(&rgb_png, native_scale as i32) {
            if let Some(hit) = hit_test(&boxes, rel_x, rel_y, 8) {
                return Some(hit);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let native_scale = 2u32;
        let (rgb_png, rw, rh) = encode_rgb_png_scaled(crop, native_scale);
        if let Some(boxes) = run_macos_ocr_boxes(&rgb_png, rw, rh, native_scale as i32) {
            if let Some(hit) = hit_test(&boxes, rel_x, rel_y, 8) {
                return Some(hit);
            }
        }
    }

    let scale = if crop.width().min(crop.height()) < 180 { 3 } else { 2 };
    let proc1 = preprocess_crop(crop, scale);
    let png1 = encode_png(&proc1);

    if let Some(tsv) = run_tesseract(&png1, "6", true) {
        let boxes = parse_tsv(&tsv, scale as i32);
        if let Some(hit) = hit_test(&boxes, rel_x, rel_y, 8) {
            return Some(hit);
        }
    }
    // Pass 2: tight single-line strip (--psm 7)
    let sy1 = ((rel_y - 22).max(0) as u32).min(crop.height());
    let sy2 = ((rel_y + 22).max(0) as u32).min(crop.height());
    if sy2 > sy1 + 14 && sy1 < crop.height() {
        let strip = imageops::crop_imm(crop, 0, sy1, crop.width(), sy2 - sy1).to_image();

        #[cfg(target_os = "windows")]
        {
            let (rgb_png2, _, _) = encode_rgb_png_scaled(&strip, 2);
            if let Some(boxes2) = run_windows_ocr_boxes(&rgb_png2, 2) {
                if let Some(hit2) = hit_test(&boxes2, rel_x, rel_y - sy1 as i32, 10) {
                    return Some(hit2);
                }
            }
        }

        #[cfg(target_os = "macos")]
        {
            let (rgb_png2, rw2, rh2) = encode_rgb_png_scaled(&strip, 2);
            if let Some(boxes2) = run_macos_ocr_boxes(&rgb_png2, rw2, rh2, 2) {
                if let Some(hit2) = hit_test(&boxes2, rel_x, rel_y - sy1 as i32, 10) {
                    return Some(hit2);
                }
            }
        }

        let proc2 = preprocess_crop(&strip, 3);
        let png2 = encode_png(&proc2);

        if let Some(tsv2) = run_tesseract(&png2, "7", true) {
            let boxes2 = parse_tsv(&tsv2, 3);
            if let Some(hit2) = hit_test(&boxes2, rel_x, rel_y - sy1 as i32, 10) {
                return Some(hit2);
            }
        }
    }
    None
}

pub fn clean_ocr_text(raw: &str) -> String {
    let s = raw.replace("\r\n", "\n").trim().to_string();
    if s.is_empty() {
        return s;
    }
    // Remove stray spaces between CJK chars
    let cjk_sp = Regex::new(r"([\u{4e00}-\u{9fff}])\s+([\u{4e00}-\u{9fff}])").unwrap();
    let mut cur = s;
    for _ in 0..3 {
        let next = cjk_sp.replace_all(&cur, "$1$2").to_string();
        if next == cur {
            break;
        }
        cur = next;
    }
    cur.trim().to_string()
}

#[cfg(target_os = "windows")]
fn winrt_path_string(path: &PathBuf) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
    let s = abs.to_string_lossy().to_string();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped.replace('/', "\\").replace('\'', "''")
}

#[cfg(target_os = "windows")]
fn run_windows_ocr_raw(path: &PathBuf, words_mode: bool) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let path_str = winrt_path_string(path);
    let output_snippet = if words_mode {
        "$res.Lines | ForEach-Object { $_.Words } | ForEach-Object { \
           $r = $_.BoundingRect; \
           Write-Output (\"{0}`t{1}`t{2}`t{3}`t{4}\" -f ([int]$r.X), ([int]$r.Y), ([int]$r.Width), ([int]$r.Height), $_.Text) \
         }"
    } else {
        "$res.Lines | ForEach-Object { Write-Output $_.Text }"
    };
    let ps = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         Add-Type -AssemblyName System.Runtime.WindowsRuntime; \
         $asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{ $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' }})[0]; \
         function Await($WinRtTask, $ResultType) {{ \
           $asTask = $asTaskGeneric.MakeGenericMethod($ResultType); \
           $netTask = $asTask.Invoke($null, @($WinRtTask)); \
           $netTask.Wait(-1) | Out-Null; \
           $netTask.Result \
         }} \
         $null = [Windows.Storage.StorageFile, Windows.Storage, ContentType=WindowsRuntime]; \
         $null = [Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics.Imaging, ContentType=WindowsRuntime]; \
         $null = [Windows.Media.Ocr.OcrEngine, Windows.Media.Ocr, ContentType=WindowsRuntime]; \
         $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync('{path_str}')) ([Windows.Storage.StorageFile]); \
         $stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream]); \
         try {{ \
           $decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder]); \
           $bitmap = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap]); \
           $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages(); \
           if ($null -eq $engine) {{ \
             $langs = [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages; \
             if ($langs.Count -gt 0) {{ $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($langs[0]) }} \
           }} \
           if ($null -ne $engine) {{ \
             $res = Await ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult]); \
             if ($res.Text -notmatch '[\\u4e00-\\u9fff]') {{ \
               $enLang = [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages | Where-Object {{ $_.LanguageTag -like 'en*' }} | Select-Object -First 1; \
               if ($null -ne $enLang -and $engine.RecognizerLanguage.LanguageTag -ne $enLang.LanguageTag) {{ \
                 $enEng = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($enLang); \
                 if ($null -ne $enEng) {{ \
                   $enRes = Await ($enEng.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult]); \
                   if (-not [string]::IsNullOrWhiteSpace($enRes.Text)) {{ $res = $enRes }} \
                 }} \
               }} \
             }} \
             {output_snippet} \
           }} \
         }} finally {{ \
           if ($null -ne $stream) {{ $stream.Dispose() }} \
         }}"
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if out.status.success() {
        let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !txt.is_empty() {
            return Some(txt);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn run_windows_ocr(path: &PathBuf) -> Option<String> {
    run_windows_ocr_raw(path, false)
}

#[cfg(target_os = "windows")]
fn run_windows_ocr_boxes(png_bytes: &[u8], scale: i32) -> Option<Vec<OcrBox>> {
    let tmp = std::env::temp_dir()
        .join(format!("hd_winocr_{}.png", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, png_bytes).ok()?;
    let raw = run_windows_ocr_raw(&tmp, true);
    let _ = std::fs::remove_file(&tmp);
    let raw = raw?;
    let mut boxes = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let text = cols[4].trim().trim_matches(PUNCT_STRIP);
        if text.is_empty() {
            continue;
        }
        let x: i32 = cols[0].parse().unwrap_or(0);
        let y: i32 = cols[1].parse().unwrap_or(0);
        let w: i32 = cols[2].parse().unwrap_or(0);
        let h: i32 = cols[3].parse().unwrap_or(0);
        if w <= 0 || h <= 0 {
            continue;
        }
        let rw = (w / scale).max(1);
        let rh = (h / scale).max(1);
        if rh > 140 {
            continue;
        }
        boxes.push(OcrBox {
            text: text.to_string(),
            x: x / scale,
            y: y / scale,
            w: rw,
            h: rh,
        });
    }
    if boxes.is_empty() {
        None
    } else {
        Some(boxes)
    }
}

#[cfg(target_os = "macos")]
fn run_macos_ocr(path: &PathBuf) -> Option<String> {
    let path_str = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let swift_code = format!(
        "import Vision; import AppKit; \
         guard let img = NSImage(contentsOfFile: \"{path_str}\"), \
               let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else {{ exit(1) }}; \
         let req = VNRecognizeTextRequest(); \
         req.recognitionLevel = .accurate; \
         req.usesLanguageCorrection = true; \
         req.recognitionLanguages = [\"en-US\", \"zh-Hans\"]; \
         try? VNImageRequestHandler(cgImage: cg, options: [:]).perform([req]); \
         let lines = (req.results ?? []).compactMap {{ $0.topCandidates(1).first?.string }}; \
         print(lines.joined(separator: \"\\n\"))"
    );
    let out = Command::new("swift")
        .args(["-e", &swift_code])
        .output()
        .ok()?;
    if out.status.success() {
        let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !txt.is_empty() {
            return Some(txt);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn run_macos_ocr_boxes(png_bytes: &[u8], img_w: u32, img_h: u32, scale: i32) -> Option<Vec<OcrBox>> {
    let tmp = std::env::temp_dir()
        .join(format!("hd_macocr_{}.png", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, png_bytes).ok()?;
    let path_str = tmp.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let swift_code = format!(
        "import Vision; import AppKit; \
         guard let img = NSImage(contentsOfFile: \"{path_str}\"), \
               let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else {{ exit(1) }}; \
         let W = Double({img_w}); let H = Double({img_h}); \
         let req = VNRecognizeTextRequest(); \
         req.recognitionLevel = .accurate; \
         req.usesLanguageCorrection = true; \
         req.recognitionLanguages = [\"en-US\", \"zh-Hans\"]; \
         try? VNImageRequestHandler(cgImage: cg, options: [:]).perform([req]); \
         for obs in (req.results ?? []) {{ \
           guard let cand = obs.topCandidates(1).first else {{ continue }}; \
           let s = cand.string; \
           var idx = s.startIndex; \
           while idx < s.endIndex {{ \
             while idx < s.endIndex && s[idx].isWhitespace {{ idx = s.index(after: idx) }}; \
             if idx >= s.endIndex {{ break }}; \
             var end = idx; \
             while end < s.endIndex && !s[end].isWhitespace {{ end = s.index(after: end) }}; \
             if let rect = try? cand.boundingBox(for: idx..<end)?.boundingBox {{ \
               let x = Int(rect.origin.x * W); \
               let y = Int((1.0 - rect.origin.y - rect.size.height) * H); \
               let w = Int(rect.size.width * W); \
               let h = Int(rect.size.height * H); \
               print(\"\\(x)\\t\\(y)\\t\\(w)\\t\\(h)\\t\\(s[idx..<end])\") \
             }}; \
             idx = end \
           }} \
         }}"
    );
    let out = Command::new("swift").args(["-e", &swift_code]).output().ok();
    let _ = std::fs::remove_file(&tmp);
    let out = out?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut boxes = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let text = cols[4].trim().trim_matches(PUNCT_STRIP);
        if text.is_empty() {
            continue;
        }
        let x: i32 = cols[0].parse().unwrap_or(0);
        let y: i32 = cols[1].parse().unwrap_or(0);
        let w: i32 = cols[2].parse().unwrap_or(0);
        let h: i32 = cols[3].parse().unwrap_or(0);
        if w <= 0 || h <= 0 {
            continue;
        }
        let rw = (w / scale).max(1);
        let rh = (h / scale).max(1);
        if rh > 140 {
            continue;
        }
        boxes.push(OcrBox {
            text: text.to_string(),
            x: x / scale,
            y: y / scale,
            w: rw,
            h: rh,
        });
    }
    if boxes.is_empty() {
        None
    } else {
        Some(boxes)
    }
}

pub fn ocr_image_file(path: &PathBuf) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    if let Some(raw) = run_windows_ocr(path) {
        return Ok(clean_ocr_text(&raw));
    }

    #[cfg(target_os = "macos")]
    if let Some(raw) = run_macos_ocr(path) {
        return Ok(clean_ocr_text(&raw));
    }

    let img = image::open(path).map_err(|e| e.to_string())?.to_rgb8();
    let scale = if img.width().min(img.height()) < 220 {
        3
    } else if img.width().min(img.height()) < 600 {
        2
    } else {
        1
    };
    let gray = preprocess_crop(&img, scale);
    let raw = run_tesseract(&encode_png(&gray), "6", false)
        .ok_or_else(|| "Tesseract OCR 失败，请确认已安装 tesseract-ocr".to_string())?;
    Ok(clean_ocr_text(&raw))
}

/// Interactive area screenshot (Linux XDG Portal / grim+slurp / scrot, macOS screencapture, Windows Snipping).
pub async fn capture_interactive_area() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        if is_wayland()
            && matches!(desktop_env().as_str(), "sway" | "hyprland")
            && which("grim")
            && which("slurp")
        {
            if let Ok(g) = Command::new("slurp").output() {
                if g.status.success() {
                    let geom = String::from_utf8_lossy(&g.stdout).trim().to_string();
                    let out = std::env::temp_dir()
                        .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
                    if Command::new("grim")
                        .args(["-g", &geom, out.to_str()?])
                        .status()
                        .ok()?
                        .success()
                    {
                        return Some(out);
                    }
                }
            }
        }

        if !is_wayland() && which("scrot") {
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            if Command::new("scrot")
                .args(["-s", out.to_str()?])
                .status()
                .ok()?
                .success()
            {
                return Some(out);
            }
        }

        // XDG Desktop Portal Screenshot (Ubuntu GNOME Wayland, KDE, X11)
        let conn = zbus::Connection::session().await.ok()?;
        let sender = conn
            .unique_name()?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let token = format!(
            "hd_shot_{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

        let req_proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            req_path.as_str(),
            "org.freedesktop.portal.Request",
        )
        .await
        .ok()?;
        let mut stream = req_proxy.receive_signal("Response").await.ok()?;

        let proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Screenshot",
        )
        .await
        .ok()?;
        let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
        opts.insert("handle_token", Value::from(token.as_str()));
        opts.insert("interactive", Value::from(true));
        let _: OwnedObjectPath = proxy.call("Screenshot", &("", opts)).await.ok()?;

        let msg = tokio::time::timeout(std::time::Duration::from_secs(60), stream.next())
            .await
            .ok()??;
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().ok()?;
        if code != 0 {
            return None;
        }
        let uri = results
            .get("uri")
            .and_then(|v| v.downcast_ref::<zbus::zvariant::Str>().ok())?;
        let parsed = url::Url::parse(uri.as_str()).ok()?;
        parsed.to_file_path().ok()
    }

    #[cfg(target_os = "macos")]
    {
        let out = std::env::temp_dir()
            .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
        let status = tokio::task::spawn_blocking({
            let o = out.clone();
            move || Command::new("screencapture").args(["-i", "-x"]).arg(&o).status()
        })
        .await
        .ok()?
        .ok()?;
        if status.success() && out.exists() {
            Some(out)
        } else {
            None
        }
    }

    #[cfg(target_os = "windows")]
    {
        // Self-contained DPI-aware multi-monitor WinForms overlay capturer:
        // avoids launching `ms-screenclip:` (which hijacks & terminates Windows screen recording!)
        // and never touches or clears the user's clipboard.
        let id = uuid::Uuid::new_v4().simple().to_string();
        let out = std::env::temp_dir().join(format!("hd_ocr_{id}.png"));
        let script_path = std::env::temp_dir().join(format!("hd_snip_{id}.ps1"));
        let out_str = out.to_string_lossy().replace('\'', "''");
        let ps_script = format!(
            r#"Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$code = @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Windows.Forms;

public class HdSnipForm : Form {{
    [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    private Bitmap _bmp;
    private Point _start;
    private Rectangle _sel;
    private bool _dragging;
    private string _outPath;

    public static void Run(string outPath) {{
        try {{ SetProcessDpiAwarenessContext(new IntPtr(-4)); }} catch {{}}
        Rectangle vs = SystemInformation.VirtualScreen;
        using (Bitmap bmp = new Bitmap(vs.Width, vs.Height, PixelFormat.Format32bppArgb)) {{
            using (Graphics g = Graphics.FromImage(bmp)) {{
                g.CopyFromScreen(vs.Left, vs.Top, 0, 0, vs.Size, CopyPixelOperation.SourceCopy);
            }}
            using (var f = new HdSnipForm(bmp, vs, outPath)) {{
                Application.Run(f);
            }}
        }}
    }}

    public HdSnipForm(Bitmap bmp, Rectangle vs, string outPath) {{
        _bmp = bmp;
        _outPath = outPath;
        this.FormBorderStyle = FormBorderStyle.None;
        this.StartPosition = FormStartPosition.Manual;
        this.Bounds = vs;
        this.TopMost = true;
        this.ShowInTaskbar = false;
        this.DoubleBuffered = true;
        this.Cursor = Cursors.Cross;
        this.KeyPreview = true;
    }}

    protected override void OnKeyDown(KeyEventArgs e) {{
        if (e.KeyCode == Keys.Escape) this.Close();
    }}

    protected override void OnMouseDown(MouseEventArgs e) {{
        if (e.Button == MouseButtons.Right) {{ this.Close(); return; }}
        if (e.Button == MouseButtons.Left) {{
            _dragging = true;
            _start = e.Location;
            _sel = new Rectangle(e.Location, Size.Empty);
        }}
    }}

    protected override void OnMouseMove(MouseEventArgs e) {{
        if (!_dragging) return;
        int x = Math.Min(_start.X, e.X);
        int y = Math.Min(_start.Y, e.Y);
        int w = Math.Abs(e.X - _start.X);
        int h = Math.Abs(e.Y - _start.Y);
        _sel = new Rectangle(x, y, w, h);
        this.Invalidate();
    }}

    protected override void OnMouseUp(MouseEventArgs e) {{
        if (!_dragging || e.Button != MouseButtons.Left) return;
        _dragging = false;
        Rectangle clip = Rectangle.Intersect(_sel, new Rectangle(0, 0, _bmp.Width, _bmp.Height));
        if (clip.Width >= 8 && clip.Height >= 8) {{
            using (Bitmap crop = _bmp.Clone(clip, _bmp.PixelFormat)) {{
                crop.Save(_outPath, ImageFormat.Png);
            }}
        }}
        this.Close();
    }}

    protected override void OnPaint(PaintEventArgs e) {{
        e.Graphics.DrawImageUnscaled(_bmp, 0, 0);
        using (var dim = new SolidBrush(Color.FromArgb(90, 0, 0, 0))) {{
            e.Graphics.FillRectangle(dim, this.ClientRectangle);
        }}
        if (_sel.Width > 0 && _sel.Height > 0) {{
            e.Graphics.DrawImage(_bmp, _sel, _sel, GraphicsUnit.Pixel);
            using (var pen = new Pen(Color.FromArgb(255, 59, 130, 246), 2f)) {{
                e.Graphics.DrawRectangle(pen, _sel);
            }}
        }}
    }}
}}
'@
Add-Type -TypeDefinition $code -ReferencedAssemblies System.Windows.Forms, System.Drawing
[HdSnipForm]::Run('{out_str}')
"#
        );
        if std::fs::write(&script_path, ps_script).is_err() {
            return None;
        }
        let sp = script_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            use std::os::windows::process::CommandExt;
            Command::new("powershell")
                .args([
                    "-STA",
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-WindowStyle",
                    "Hidden",
                    "-File",
                ])
                .arg(&sp)
                .creation_flags(0x08000000)
                .status()
        })
        .await;
        let _ = std::fs::remove_file(&script_path);
        if out.exists() {
            Some(out)
        } else {
            None
        }
    }
}
