//! Windows.Media.Ocr engine caching and RGBA recognition passes.

mod boxes;
mod screenshot;

pub use boxes::{
    ocr_boxes_from_gray, ocr_boxes_from_rgb, ocr_boxes_from_rgb_en, ocr_file_lines, ocr_rgb_lines,
    WinOcrLinesOutcome,
};

use std::path::PathBuf;
use std::sync::OnceLock;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use super::super::preprocess::{binarize_crop_adaptive, extract_white_text_mask};
use super::super::word_hit::is_cjk;
use super::super::{looks_garbled_latin, score_ocr_text};

struct CachedEngines {
    primary: Option<OcrEngine>,
    primary_is_english: bool,
    english: Option<OcrEngine>,
    chinese: Option<OcrEngine>,
}

// OcrEngine is an agile WinRT object (safe to call from MTA threads).
unsafe impl Send for CachedEngines {}
unsafe impl Sync for CachedEngines {}

static ENGINES: OnceLock<CachedEngines> = OnceLock::new();

fn find_engine_by_prefix(prefix: &str) -> Option<OcrEngine> {
    let langs = OcrEngine::AvailableRecognizerLanguages().ok()?;
    let n = langs.Size().unwrap_or(0);
    for i in 0..n {
        if let Ok(lang) = langs.GetAt(i) {
            if let Ok(tag) = lang.LanguageTag() {
                if tag.to_string().to_ascii_lowercase().starts_with(prefix) {
                    if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&lang) {
                        return Some(eng);
                    }
                }
            }
        }
    }
    None
}

fn get_engines() -> &'static CachedEngines {
    ENGINES.get_or_init(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let primary = OcrEngine::TryCreateFromUserProfileLanguages().ok().or_else(|| {
            let langs = OcrEngine::AvailableRecognizerLanguages().ok()?;
            if langs.Size().unwrap_or(0) > 0 {
                let first = langs.GetAt(0).ok()?;
                OcrEngine::TryCreateFromLanguage(&first).ok()
            } else {
                None
            }
        });

        let primary_tag = primary
            .as_ref()
            .and_then(|e| e.RecognizerLanguage().ok())
            .and_then(|l| l.LanguageTag().ok())
            .map(|s| s.to_string().to_ascii_lowercase())
            .unwrap_or_default();

        let english = if primary_tag.starts_with("en") {
            None
        } else {
            find_engine_by_prefix("en")
        };

        let chinese = if primary_tag.starts_with("zh") {
            None
        } else {
            find_engine_by_prefix("zh-hans").or_else(|| find_engine_by_prefix("zh"))
        };

        let primary_is_english = primary_tag.starts_with("en");
        CachedEngines {
            primary,
            primary_is_english,
            english,
            chinese,
        }
    })
}

fn ocr_result_text(res: &OcrResult) -> String {
    if let Ok(lines) = res.Lines() {
        let mut out = Vec::new();
        for i in 0..lines.Size().unwrap_or(0) {
            if let Ok(line) = lines.GetAt(i) {
                if let Ok(t) = line.Text() {
                    let s = t.to_string();
                    if !s.trim().is_empty() {
                        out.push(s);
                    }
                }
            }
        }
        return out.join("\n").trim().to_string();
    }
    res.Text()
        .map(|s| s.to_string().trim().to_string())
        .unwrap_or_default()
}

fn recognize_rgba(rgba: &image::RgbaImage, try_all_langs: bool) -> Option<OcrResult> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let engines = get_engines();
    let primary = engines.primary.as_ref()?;

    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in rgba.pixels() {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(px[3]);
    }

    let writer = DataWriter::new().ok()?;
    writer.WriteBytes(&bgra).ok()?;
    let ibuf = writer.DetachBuffer().ok()?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .ok()?;

    let mut best_res = primary.RecognizeAsync(&bitmap).ok()?.join().ok()?;
    let mut best_text = ocr_result_text(&best_res);
    let mut best_score = score_ocr_text(&best_text);

    let cjk_count = best_text.chars().filter(|&c| is_cjk(c)).count();
    let latin_count = best_text.chars().filter(|c| c.is_ascii_alphabetic()).count();
    if try_all_langs
        || cjk_count == 0
        || latin_count >= cjk_count
        || looks_garbled_latin(&best_text)
    {
        if let Some(ref en_eng) = engines.english {
            if let Ok(op) = en_eng.RecognizeAsync(&bitmap) {
                if let Ok(en_res) = op.join() {
                    let en_txt = ocr_result_text(&en_res);
                    let en_score = score_ocr_text(&en_txt);
                    if !en_txt.is_empty() && en_score >= best_score {
                        best_res = en_res;
                        best_text = en_txt;
                        best_score = en_score;
                    }
                }
            }
        }
    }

    // If profile language is non-Chinese (e.g. en-GB) and zh-Hans is installed,
    // also try Chinese when doing full screenshot OCR or when Latin output looks garbled.
    if let Some(ref zh_eng) = engines.chinese {
        if try_all_langs || best_text.is_empty() || looks_garbled_latin(&best_text) {
            if let Ok(op) = zh_eng.RecognizeAsync(&bitmap) {
                if let Ok(zh_res) = op.join() {
                    let zh_txt = ocr_result_text(&zh_res);
                    let zh_score = score_ocr_text(&zh_txt);
                    if !zh_txt.is_empty() && zh_score > best_score {
                        best_res = zh_res;
                    }
                }
            }
        }
    }

    Some(best_res)
}

pub fn ocr_rgb(rgb_in: &image::RgbImage) -> Option<String> {
    let (w, h) = rgb_in.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).min(4096);
    let owned;
    let rgb = if w > max_dim || h > max_dim {
        let ratio = (max_dim as f32 / w.max(h) as f32).min(1.0);
        let nw = ((w as f32 * ratio).round() as u32).max(1);
        let nh = ((h as f32 * ratio).round() as u32).max(1);
        owned = image::imageops::resize(rgb_in, nw, nh, image::imageops::FilterType::Lanczos3);
        &owned
    } else if w * 2 <= max_dim
        && h * 2 <= max_dim
        && (w < 1400 || h < 600)
        && screenshot::needs_2x_upscale(rgb_in)
    {
        let scale = 2u32;
        owned = image::imageops::resize(
            rgb_in,
            w * scale,
            h * scale,
            image::imageops::FilterType::Lanczos3,
        );
        &owned
    } else {
        rgb_in
    };

    let rgba = image::DynamicImage::ImageRgb8(rgb.clone()).to_rgba8();
    let mut best_text = recognize_rgba(&rgba, true)
        .map(|r| ocr_result_text(&r))
        .unwrap_or_default();
    let mut best_score = score_ocr_text(&best_text);

    // If raw screenshot OCR failed or looks garbled (e.g. white text over busy photo),
    // retry with white-text mask and adaptive binarization and keep the best result.
    if best_text.is_empty() || looks_garbled_latin(&best_text) {
        for candidate_gray in [
            extract_white_text_mask(rgb, 1),
            binarize_crop_adaptive(rgb, 1),
        ] {
            let c_rgba = image::DynamicImage::ImageLuma8(candidate_gray).to_rgba8();
            if let Some(res) = recognize_rgba(&c_rgba, true) {
                let txt = ocr_result_text(&res);
                let sc = score_ocr_text(&txt);
                if !txt.is_empty() && sc > best_score {
                    best_text = txt;
                    best_score = sc;
                }
            }
        }
    }

    if best_text.is_empty() {
        None
    } else {
        Some(best_text)
    }
}

pub fn ocr_file(path: &PathBuf) -> Option<String> {
    let rgb = image::open(path).ok()?.to_rgb8();
    ocr_rgb(&rgb)
}

fn recognize_all_langs_rgba(rgba: &image::RgbaImage) -> Vec<(OcrResult, bool)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let engines = get_engines();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in rgba.pixels() {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(px[3]);
    }
    let Ok(writer) = DataWriter::new() else {
        return Vec::new();
    };
    if writer.WriteBytes(&bgra).is_err() {
        return Vec::new();
    }
    let Ok(ibuf) = writer.DetachBuffer() else {
        return Vec::new();
    };
    let Ok(bitmap) = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
        BitmapAlphaMode::Premultiplied,
    ) else {
        return Vec::new();
    };

    let mut results = Vec::new();
    for (eng_opt, is_en_only) in [
        (&engines.primary, engines.primary_is_english),
        (&engines.english, true),
        (&engines.chinese, false),
    ] {
        if let Some(ref eng) = eng_opt {
            if let Ok(op) = eng.RecognizeAsync(&bitmap) {
                if let Ok(r) = op.join() {
                    results.push((r, is_en_only));
                }
            }
        }
    }
    results
}

fn recognize_en_only_rgba(rgba: &image::RgbaImage) -> Option<OcrResult> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let engines = get_engines();
    let en_eng = engines.english.as_ref().or(if engines.primary_is_english {
        engines.primary.as_ref()
    } else {
        None
    })?;

    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in rgba.pixels() {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(px[3]);
    }
    let writer = DataWriter::new().ok()?;
    writer.WriteBytes(&bgra).ok()?;
    let ibuf = writer.DetachBuffer().ok()?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .ok()?;
    en_eng.RecognizeAsync(&bitmap).ok()?.join().ok()
}

pub fn prewarm() {
    let _ = get_engines();
}

