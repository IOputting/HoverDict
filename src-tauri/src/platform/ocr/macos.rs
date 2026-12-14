use std::path::PathBuf;
use std::process::Command;

use super::word_hit::{clean_word_token, OcrBox};
use super::OcrBlock;
const MACOS_OCR_HELPER_SRC: &str = r#"import Vision
import AppKit
import Foundation
import NaturalLanguage

let args = CommandLine.arguments
guard args.count >= 3 else { exit(1) }
let mode = args[1]
let path = args[2]
guard let img = NSImage(contentsOfFile: path),
      let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else { exit(1) }

let req = VNRecognizeTextRequest()
req.recognitionLevel = .accurate
req.usesLanguageCorrection = true
req.recognitionLanguages = ["en-US", "zh-Hans", "zh-Hant", "ja-JP", "ko-KR"]
if #available(macOS 13.0, *) {
    req.automaticallyDetectsLanguage = true
}
try? VNImageRequestHandler(cgImage: cg, options: [:]).perform([req])

if mode == "text" {
    let lines = (req.results ?? []).compactMap { $0.topCandidates(1).first?.string }
    print(lines.joined(separator: "\n"))
} else if mode == "lines" {
    let W = Double(cg.width)
    let H = Double(cg.height)
    for obs in (req.results ?? []) {
        guard let cand = obs.topCandidates(1).first else { continue }
        let s = cand.string.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.isEmpty { continue }
        let rect = obs.boundingBox
        let x = Int(rect.origin.x * W)
        let y = Int((1.0 - rect.origin.y - rect.size.height) * H)
        let w = Int(rect.size.width * W)
        let h = Int(rect.size.height * H)
        print("\(x)\t\(y)\t\(w)\t\(h)\t\(s)")
    }
} else if mode == "boxes" {
    let W = args.count >= 4 ? (Double(args[3]) ?? Double(cg.width)) : Double(cg.width)
    let H = args.count >= 5 ? (Double(args[4]) ?? Double(cg.height)) : Double(cg.height)
    let tokenizer = NLTokenizer(unit: .word)
    for obs in (req.results ?? []) {
        guard let cand = obs.topCandidates(1).first else { continue }
        let s = cand.string
        tokenizer.string = s
        var emitted = false
        tokenizer.enumerateTokens(in: s.startIndex..<s.endIndex) { range, _ in
            let token = s[range].trimmingCharacters(in: .whitespacesAndNewlines)
            if !token.isEmpty, let rect = try? cand.boundingBox(for: range)?.boundingBox {
                let x = Int(rect.origin.x * W)
                let y = Int((1.0 - rect.origin.y - rect.size.height) * H)
                let w = Int(rect.size.width * W)
                let h = Int(rect.size.height * H)
                print("\(x)\t\(y)\t\(w)\t\(h)\t\(token)")
                emitted = true
            }
            return true
        }
        if !emitted {
            var idx = s.startIndex
            while idx < s.endIndex {
                while idx < s.endIndex && s[idx].isWhitespace { idx = s.index(after: idx) }
                if idx >= s.endIndex { break }
                var end = idx
                while end < s.endIndex && !s[end].isWhitespace { end = s.index(after: end) }
                if let rect = try? cand.boundingBox(for: idx..<end)?.boundingBox {
                    let x = Int(rect.origin.x * W)
                    let y = Int((1.0 - rect.origin.y - rect.size.height) * H)
                    let w = Int(rect.size.width * W)
                    let h = Int(rect.size.height * H)
                    print("\(x)\t\(y)\t\(w)\t\(h)\t\(s[idx..<end])")
                }
                idx = end
            }
        }
    }
}
"#;

pub(super) fn get_macos_ocr_helper() -> Option<&'static PathBuf> {
    static HELPER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    HELPER
        .get_or_init(|| {
            let mut h: u64 = 14695981039346656037;
            for b in MACOS_OCR_HELPER_SRC.as_bytes() {
                h ^= *b as u64;
                h = h.wrapping_mul(1099511628211);
            }
            let dir = crate::core::config::cache_dir();
            let _ = std::fs::create_dir_all(&dir);
            let bin = dir.join(format!("ocr-helper-{h:016x}"));
            if bin.is_file() {
                return Some(bin);
            }
            let src = std::env::temp_dir()
                .join(format!("hd_ocr_helper_{}.swift", uuid::Uuid::new_v4().simple()));
            let tmp_bin = dir.join(format!("ocr-helper-{h:016x}.{}.tmp", uuid::Uuid::new_v4().simple()));
            if std::fs::write(&src, MACOS_OCR_HELPER_SRC).is_err() {
                return None;
            }
            let ok = Command::new("swiftc")
                .args(["-O"])
                .arg(&src)
                .arg("-o")
                .arg(&tmp_bin)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            let _ = std::fs::remove_file(&src);
            if ok && tmp_bin.is_file() {
                if std::fs::rename(&tmp_bin, &bin).is_ok() {
                    return Some(bin);
                }
                let _ = std::fs::remove_file(&tmp_bin);
            }
            None
        })
        .as_ref()
}

pub(super) fn run_macos_ocr(path: &PathBuf) -> Option<String> {
    if let Some(helper) = get_macos_ocr_helper() {
        let out = Command::new(helper).arg("text").arg(path).output().ok()?;
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !txt.is_empty() {
                return Some(txt);
            }
        }
        return None;
    }

    // Fallback to `swift -e` if swiftc is unavailable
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

pub(super) fn run_macos_ocr_boxes(png_bytes: &[u8], img_w: u32, img_h: u32, scale: i32) -> Option<Vec<OcrBox>> {
    let tmp = std::env::temp_dir()
        .join(format!("hd_macocr_{}.png", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, png_bytes).ok()?;

    let out = if let Some(helper) = get_macos_ocr_helper() {
        Command::new(helper)
            .args(["boxes"])
            .arg(&tmp)
            .arg(img_w.to_string())
            .arg(img_h.to_string())
            .output()
            .ok()
    } else {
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
        Command::new("swift").args(["-e", &swift_code]).output().ok()
    };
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
        let text = clean_word_token(cols[4]);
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

pub(super) fn run_macos_ocr_lines(path: &PathBuf) -> Option<(Vec<OcrBlock>, u32, u32)> {
    let helper = get_macos_ocr_helper()?;
    let (ow, oh) = image::image_dimensions(path).ok()?;
    let out = Command::new(helper).arg("lines").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut lines = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let text = cols[4].trim();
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
        lines.push(OcrBlock {
            text: text.to_string(),
            x,
            y,
            w,
            h,
            line_count: 1,
        });
    }
    if lines.is_empty() {
        None
    } else {
        Some((lines, ow, oh))
    }
}

