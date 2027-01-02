//! Windows.Media.Ocr engine caching and RGBA recognition passes.

mod boxes;
mod screenshot;

pub use boxes::{
    ocr_boxes_from_gray, ocr_boxes_from_rgb, ocr_boxes_from_rgb_en, ocr_rgb_lines_cancellable,
    WinOcrLinesOutcome,
};

use std::path::PathBuf;
use std::sync::OnceLock;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;

use super::super::preprocess::{binarize_crop_adaptive, extract_white_text_mask, gray_has_ink};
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

fn bitmap_from_rgb(rgb: &image::RgbImage) -> Option<SoftwareBitmap> {
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let raw = rgb.as_raw();
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in raw.as_chunks::<3>().0 {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(255);
    }
    let writer = DataWriter::new().ok()?;
    writer.WriteBytes(&bgra).ok()?;
    let ibuf = writer.DetachBuffer().ok()?;
    SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .ok()
}

fn bitmap_from_gray(gray: &image::GrayImage) -> Option<SoftwareBitmap> {
    let (w, h) = gray.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let writer = DataWriter::new().ok()?;
    writer.WriteBytes(gray.as_raw()).ok()?;
    let ibuf = writer.DetachBuffer().ok()?;
    SoftwareBitmap::CreateCopyFromBuffer(&ibuf, BitmapPixelFormat::Gray8, w as i32, h as i32).ok()
}

fn pick_best_ocr_result<T>(
    candidates: impl IntoIterator<Item = (T, String, bool)>,
) -> Option<T> {
    let mut best: Option<(T, i32)> = None;
    for (res, txt, prefer_on_tie) in candidates {
        let score = score_ocr_text(&txt);
        match &best {
            None => best = Some((res, score)),
            Some((_, best_score)) => {
                if !txt.is_empty()
                    && (if prefer_on_tie {
                        score >= *best_score
                    } else {
                        score > *best_score
                    })
                {
                    best = Some((res, score));
                }
            }
        }
    }
    best.map(|(res, _)| res)
}

fn recognize_bitmap(bitmap: &SoftwareBitmap) -> Option<OcrResult> {
    let engines = get_engines();

    // Launch all installed language engines independently on the shared immutable SoftwareBitmap
    // so a missing or failing primary engine never discards auxiliary language results.
    let primary_op = engines
        .primary
        .as_ref()
        .and_then(|eng| eng.RecognizeAsync(bitmap).ok());
    let en_op = engines
        .english
        .as_ref()
        .and_then(|eng| eng.RecognizeAsync(bitmap).ok());
    let zh_op = engines
        .chinese
        .as_ref()
        .and_then(|eng| eng.RecognizeAsync(bitmap).ok());

    let mut results: Vec<(OcrResult, String, bool)> = Vec::with_capacity(3);
    for (op_opt, prefer_on_tie) in [(primary_op, false), (en_op, true), (zh_op, false)] {
        if let Some(op) = op_opt {
            if let Ok(res) = op.join() {
                let txt = ocr_result_text(&res);
                results.push((res, txt, prefer_on_tie));
            }
        }
    }
    pick_best_ocr_result(results)
}

fn recognize_rgb(rgb: &image::RgbImage) -> Option<OcrResult> {
    let bitmap = bitmap_from_rgb(rgb)?;
    recognize_bitmap(&bitmap)
}

fn recognize_gray(gray: &image::GrayImage) -> Option<OcrResult> {
    let bitmap = bitmap_from_gray(gray)?;
    recognize_bitmap(&bitmap)
}

pub fn ocr_rgb_cancellable(
    rgb_in: &image::RgbImage,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    if is_cancelled() {
        return None;
    }
    let _com = crate::platform::ComApartment::enter()?;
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

    if is_cancelled() {
        return None;
    }
    let mut best_text = recognize_rgb(rgb)
        .map(|r| ocr_result_text(&r))
        .unwrap_or_default();
    let mut best_score = score_ocr_text(&best_text);

    // If raw screenshot OCR failed or looks garbled (e.g. white text over busy photo),
    // lazily try white-text mask first and only compute adaptive binarization if still needed.
    // Skip blank masks and byte-identical duplicates to avoid redundant WinRT calls.
    if (best_text.is_empty() || looks_garbled_latin(&best_text)) && !is_cancelled() {
        let white_mask = extract_white_text_mask(rgb, 1);
        if gray_has_ink(&white_mask) && !is_cancelled() {
            if let Some(res) = recognize_gray(&white_mask) {
                let txt = ocr_result_text(&res);
                let sc = score_ocr_text(&txt);
                if !txt.is_empty() && sc > best_score {
                    best_text = txt;
                    best_score = sc;
                }
            }
        }
        if (best_text.is_empty() || looks_garbled_latin(&best_text)) && !is_cancelled() {
            let adapt = binarize_crop_adaptive(rgb, 1);
            if gray_has_ink(&adapt) && adapt.as_raw() != white_mask.as_raw() && !is_cancelled() {
                if let Some(res) = recognize_gray(&adapt) {
                    let txt = ocr_result_text(&res);
                    let sc = score_ocr_text(&txt);
                    if !txt.is_empty() && sc > best_score {
                        best_text = txt;
                    }
                }
            }
        }
    }

    if is_cancelled() || best_text.is_empty() {
        None
    } else {
        Some(best_text)
    }
}

pub fn ocr_file_cancellable(
    path: &PathBuf,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    if is_cancelled() {
        return None;
    }
    let rgb = image::open(path).ok()?.to_rgb8();
    ocr_rgb_cancellable(&rgb, is_cancelled)
}

fn recognize_all_langs_bitmap(bitmap: &SoftwareBitmap) -> Vec<(OcrResult, bool)> {
    let engines = get_engines();
    // Launch all installed language engines concurrently on the shared immutable SoftwareBitmap.
    let mut ops = Vec::with_capacity(3);
    for (eng_opt, is_en_only) in [
        (&engines.primary, engines.primary_is_english),
        (&engines.english, true),
        (&engines.chinese, false),
    ] {
        if let Some(ref eng) = eng_opt {
            if let Ok(op) = eng.RecognizeAsync(bitmap) {
                ops.push((op, is_en_only));
            }
        }
    }
    ops.into_iter()
        .filter_map(|(op, is_en_only)| op.join().ok().map(|r| (r, is_en_only)))
        .collect()
}

fn recognize_all_langs_rgb(rgb: &image::RgbImage) -> Vec<(OcrResult, bool)> {
    let Some(bitmap) = bitmap_from_rgb(rgb) else {
        return Vec::new();
    };
    recognize_all_langs_bitmap(&bitmap)
}

fn recognize_all_langs_gray(gray: &image::GrayImage) -> Vec<(OcrResult, bool)> {
    let Some(bitmap) = bitmap_from_gray(gray) else {
        return Vec::new();
    };
    recognize_all_langs_bitmap(&bitmap)
}

pub fn has_english_engine() -> bool {
    let engines = get_engines();
    engines.english.is_some() || engines.primary_is_english
}

fn recognize_en_only_rgb(rgb: &image::RgbImage) -> Option<OcrResult> {
    let engines = get_engines();
    let en_eng = engines.english.as_ref().or(if engines.primary_is_english {
        engines.primary.as_ref()
    } else {
        None
    })?;
    let bitmap = bitmap_from_rgb(rgb)?;
    en_eng.RecognizeAsync(&bitmap).ok()?.join().ok()
}

pub fn prewarm() {
    let Some(_com) = crate::platform::ComApartment::enter() else {
        return;
    };
    let _ = get_engines();
}

#[cfg(test)]
mod tests {
    use super::pick_best_ocr_result;

    #[test]
    fn pick_best_ocr_result_keeps_auxiliary_when_primary_absent_or_empty() {
        // Primary failed/absent -> English auxiliary result still wins.
        assert_eq!(
            pick_best_ocr_result(vec![("en", "Hello world".to_string(), true)]),
            Some("en")
        );
        // Primary returned empty -> English wins.
        assert_eq!(
            pick_best_ocr_result(vec![
                ("primary", String::new(), false),
                ("en", "Settings".to_string(), true),
            ]),
            Some("en")
        );
        // Tie between primary and English prefers English (prefer_on_tie = true).
        assert_eq!(
            pick_best_ocr_result(vec![
                ("primary", "Hello".to_string(), false),
                ("en", "Hello".to_string(), true),
            ]),
            Some("en")
        );
        // Tie between primary and Chinese keeps primary (prefer_on_tie = false).
        assert_eq!(
            pick_best_ocr_result(vec![
                ("primary", "中文测试".to_string(), false),
                ("zh", "中文测试".to_string(), false),
            ]),
            Some("primary")
        );
        assert_eq!(pick_best_ocr_result(Vec::<(&str, String, bool)>::new()), None);
    }
}

