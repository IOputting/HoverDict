use image::{GrayImage, RgbImage};
use std::path::PathBuf;

pub(super) use super::preprocess::{
    binarize_crop_adaptive, extract_white_text_mask, pad_border_rgb, pad_white,
};
pub(super) use super::word_hit::{
    clean_word_token, filter_en_boxes_overlapping_cjk, is_cjk, split_mixed_script_boxes, OcrBox,
};
pub(super) use super::{looks_garbled_latin, score_ocr_text, OcrBlock};
pub(super) mod win_ocr {
    use super::{
        binarize_crop_adaptive, clean_word_token, extract_white_text_mask,
        filter_en_boxes_overlapping_cjk, is_cjk, looks_garbled_latin, pad_border_rgb, pad_white,
        score_ocr_text, split_mixed_script_boxes, OcrBlock, OcrBox,
    };
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::{OcrEngine, OcrResult};
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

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

    fn extract_line_blocks(res: &OcrResult, scale_x: f32, scale_y: f32) -> Vec<OcrBlock> {
        let Ok(lines) = res.Lines() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in 0..lines.Size().unwrap_or(0) {
            let Ok(line) = lines.GetAt(i) else { continue };
            let Ok(words) = line.Words() else { continue };
            let mut spans: Vec<(String, i32, i32, i32, i32)> = Vec::new();
            for j in 0..words.Size().unwrap_or(0) {
                let Ok(w) = words.GetAt(j) else { continue };
                let Ok(r) = w.BoundingRect() else { continue };
                if r.Width <= 0.0 || r.Height <= 0.0 {
                    continue;
                }
                let txt = w
                    .Text()
                    .map(|t| t.to_string().trim().to_string())
                    .unwrap_or_default();
                if txt.is_empty() {
                    continue;
                }
                let x0 = (r.X / scale_x).floor() as i32;
                let y0 = (r.Y / scale_y).floor() as i32;
                let x1 = ((r.X + r.Width) / scale_x).ceil().max((x0 + 1) as f32) as i32;
                let y1 = ((r.Y + r.Height) / scale_y).ceil().max((y0 + 1) as f32) as i32;
                spans.push((txt, x0, y0, x1, y1));
            }
            if spans.is_empty() {
                continue;
            }
            spans.sort_by_key(|s| s.1);
            // Split WinRT lines that span across wide horizontal gaps (multi-column / buttons)
            let mut cur_words: Vec<String> = Vec::new();
            let mut bx0 = 0i32;
            let mut by0 = 0i32;
            let mut bx1 = 0i32;
            let mut by1 = 0i32;
            for (txt, x0, y0, x1, y1) in spans {
                if cur_words.is_empty() {
                    bx0 = x0;
                    by0 = y0;
                    bx1 = x1;
                    by1 = y1;
                    cur_words.push(txt);
                    continue;
                }
                let cur_h = (by1 - by0).max(y1 - y0).max(12);
                let gap_x = x0 - bx1;
                let split_thresh = ((cur_h as f32) * 2.6).round() as i32;
                if gap_x > split_thresh.max(40) {
                    out.push(OcrBlock {
                        text: cur_words.join(" "),
                        x: bx0,
                        y: by0,
                        w: (bx1 - bx0).max(1),
                        h: (by1 - by0).max(1),
                        line_count: 1,
                    });
                    cur_words.clear();
                    bx0 = x0;
                    by0 = y0;
                    bx1 = x1;
                    by1 = y1;
                    cur_words.push(txt);
                } else {
                    bx0 = bx0.min(x0);
                    by0 = by0.min(y0);
                    bx1 = bx1.max(x1);
                    by1 = by1.max(y1);
                    cur_words.push(txt);
                }
            }
            if !cur_words.is_empty() {
                out.push(OcrBlock {
                    text: cur_words.join(" "),
                    x: bx0,
                    y: by0,
                    w: (bx1 - bx0).max(1),
                    h: (by1 - by0).max(1),
                    line_count: 1,
                });
            }
        }
        out
    }

    fn recognize_tile_lines(rgb: &image::RgbImage, ox: i32, oy: i32, sx: f32, sy: f32) -> Vec<OcrBlock> {
        let rgba = image::DynamicImage::ImageRgb8(rgb.clone()).to_rgba8();
        let mut best_res = recognize_rgba(&rgba, true);
        let best_text = best_res.as_ref().map(ocr_result_text).unwrap_or_default();
        let mut best_score = score_ocr_text(&best_text);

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
                        best_score = sc;
                        best_res = Some(res);
                    }
                }
            }
        }
        let Some(res) = best_res else {
            return Vec::new();
        };
        let mut lines = extract_line_blocks(&res, sx, sy);
        for b in &mut lines {
            b.x += ox;
            b.y += oy;
        }
        lines
    }

    pub fn ocr_file_lines(path: &PathBuf) -> Option<(Vec<OcrBlock>, u32, u32)> {
        let rgb = image::open(path).ok()?.to_rgb8();
        let (ow, oh) = rgb.dimensions();
        if ow == 0 || oh == 0 {
            return None;
        }
        let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).min(4096);

        let lines = if ow > max_dim || oh > max_dim {
            // Preserve 1:1 native sharpness on 2K/4K full-page captures by tiling with
            // slight overlap instead of downscaling small body text into blur.
            let step = max_dim.saturating_sub(160).max(1200);
            let overlap = 80u32;
            let cols = ow.div_ceil(step);
            let rows = oh.div_ceil(step);
            let mut merged: Vec<OcrBlock> = Vec::new();
            for r in 0..rows {
                let ty = (r * step).saturating_sub(if r > 0 { overlap } else { 0 });
                let th = (oh - ty).min(max_dim);
                for c in 0..cols {
                    let tx = (c * step).saturating_sub(if c > 0 { overlap } else { 0 });
                    let tw = (ow - tx).min(max_dim);
                    let tile = image::imageops::crop_imm(&rgb, tx, ty, tw, th).to_image();
                    for cand in recognize_tile_lines(&tile, tx as i32, ty as i32, 1.0, 1.0) {
                        let dup = merged.iter().any(|existing| {
                            let ox = (existing.x + existing.w).min(cand.x + cand.w)
                                - existing.x.max(cand.x);
                            let oy = (existing.y + existing.h).min(cand.y + cand.h)
                                - existing.y.max(cand.y);
                            if ox <= 0 || oy <= 0 {
                                return false;
                            }
                            let min_area = (existing.w.max(1) as i64 * existing.h.max(1) as i64)
                                .min(cand.w.max(1) as i64 * cand.h.max(1) as i64)
                                .max(1);
                            (ox as i64 * oy as i64) * 100 >= min_area * 45
                        });
                        if !dup {
                            merged.push(cand);
                        }
                    }
                }
            }
            merged
        } else if ow * 2 <= max_dim && oh * 2 <= max_dim && (ow < 1400 || oh < 600) {
            let up = image::imageops::resize(&rgb, ow * 2, oh * 2, image::imageops::FilterType::Lanczos3);
            let (rw, rh) = up.dimensions();
            recognize_tile_lines(&up, 0, 0, rw as f32 / ow as f32, rh as f32 / oh as f32)
        } else {
            recognize_tile_lines(&rgb, 0, 0, 1.0, 1.0)
        };

        if lines.is_empty() {
            None
        } else {
            Some((lines, ow, oh))
        }
    }

    pub fn ocr_file(path: &PathBuf) -> Option<String> {
        let mut rgb = image::open(path).ok()?.to_rgb8();
        let (w, h) = rgb.dimensions();
        if w == 0 || h == 0 {
            return None;
        }
        let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).min(4096);
        if w > max_dim || h > max_dim {
            let ratio = (max_dim as f32 / w.max(h) as f32).min(1.0);
            let nw = ((w as f32 * ratio).round() as u32).max(1);
            let nh = ((h as f32 * ratio).round() as u32).max(1);
            rgb = image::imageops::resize(&rgb, nw, nh, image::imageops::FilterType::Lanczos3);
        } else if w * 2 <= max_dim && h * 2 <= max_dim && (w < 1400 || h < 600) {
            let scale = 2u32;
            rgb = image::imageops::resize(
                &rgb,
                w * scale,
                h * scale,
                image::imageops::FilterType::Lanczos3,
            );
        }

        let rgba = image::DynamicImage::ImageRgb8(rgb.clone()).to_rgba8();
        let mut best_text = recognize_rgba(&rgba, true)
            .map(|r| ocr_result_text(&r))
            .unwrap_or_default();
        let mut best_score = score_ocr_text(&best_text);

        // If raw screenshot OCR failed or looks garbled (e.g. white text over busy photo),
        // retry with white-text mask and adaptive binarization and keep the best result.
        if best_text.is_empty() || looks_garbled_latin(&best_text) {
            for candidate_gray in [
                extract_white_text_mask(&rgb, 1),
                binarize_crop_adaptive(&rgb, 1),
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

    const WIN_BOX_PAD: u32 = 16;

    fn extract_boxes(res: &OcrResult, scale: i32, pad_px: u32) -> Option<Vec<OcrBox>> {
        let lines = res.Lines().ok()?;
        let sc = scale.max(1) as f32;
        let pad_f = pad_px as f32;
        let mut boxes = Vec::new();
        for i in 0..lines.Size().unwrap_or(0) {
            let Ok(line) = lines.GetAt(i) else { continue };
            let Ok(words) = line.Words() else { continue };
            for j in 0..words.Size().unwrap_or(0) {
                let Ok(word) = words.GetAt(j) else { continue };
                let Ok(rect) = word.BoundingRect() else {
                    continue;
                };
                if rect.Width <= 0.0 || rect.Height <= 0.0 {
                    continue;
                }
                let Ok(raw_text) = word.Text() else { continue };
                let text = raw_text.to_string();
                let cleaned = clean_word_token(&text);
                if cleaned.is_empty() {
                    continue;
                }
                let x0 = (rect.X - pad_f).max(0.0);
                let y0 = (rect.Y - pad_f).max(0.0);
                let x1 = (rect.X + rect.Width - pad_f).max(x0 + 1.0);
                let y1 = (rect.Y + rect.Height - pad_f).max(y0 + 1.0);
                let bx = (x0 / sc).floor() as i32;
                let by = (y0 / sc).floor() as i32;
                let bx2 = (x1 / sc).ceil() as i32;
                let by2 = (y1 / sc).ceil() as i32;
                let rw = (bx2 - bx).max(1);
                let rh = (by2 - by).max(1);
                if rh > 160 {
                    continue;
                }
                boxes.push(OcrBox {
                    text: cleaned,
                    x: bx,
                    y: by,
                    w: rw,
                    h: rh,
                });
            }
        }
        if boxes.is_empty() {
            None
        } else {
            Some(boxes)
        }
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

    fn extract_filtered_box_sets(
        results: &[(OcrResult, bool)],
        scale: i32,
        pad_px: u32,
    ) -> Vec<Vec<OcrBox>> {
        let extracted: Vec<(Vec<OcrBox>, bool)> = results
            .iter()
            .filter_map(|(r, is_en_only)| {
                extract_boxes(r, scale, pad_px).map(|b| (b, *is_en_only))
            })
            .collect();

        // Collect actual CJK character bounding boxes from CJK-capable engines (after splitting
        // mixed CJK+Latin boxes so clean English sub-ranges are not treated as CJK).
        let mut cjk_boxes: Vec<OcrBox> = Vec::new();
        for (boxes, is_en_only) in &extracted {
            if !*is_en_only {
                for b in split_mixed_script_boxes(boxes) {
                    if b.text.chars().any(is_cjk) {
                        cjk_boxes.push(b);
                    }
                }
            }
        }

        extracted
            .into_iter()
            .filter_map(|(boxes, is_en_only)| {
                let filtered = if is_en_only {
                    filter_en_boxes_overlapping_cjk(boxes, &cjk_boxes)
                } else {
                    boxes
                };
                if filtered.is_empty() {
                    None
                } else {
                    Some(filtered)
                }
            })
            .collect()
    }

    pub fn ocr_boxes_from_rgb(rgb: &image::RgbImage, scale: u32) -> Vec<Vec<OcrBox>> {
        let scaled = if scale > 1 {
            image::imageops::resize(
                rgb,
                rgb.width() * scale,
                rgb.height() * scale,
                image::imageops::FilterType::Lanczos3,
            )
        } else {
            rgb.clone()
        };
        let padded = pad_border_rgb(&scaled, WIN_BOX_PAD);
        let rgba = image::DynamicImage::ImageRgb8(padded).to_rgba8();
        let sc = scale.max(1) as i32;
        let results = recognize_all_langs_rgba(&rgba);
        extract_filtered_box_sets(&results, sc, WIN_BOX_PAD)
    }

    pub fn prewarm() {
        let _ = get_engines();
    }

    pub fn ocr_boxes_from_gray(gray: &image::GrayImage, scale: i32) -> Vec<Vec<OcrBox>> {
        let padded = pad_white(gray, WIN_BOX_PAD);
        let rgba = image::DynamicImage::ImageLuma8(padded).to_rgba8();
        let sc = scale.max(1);
        let results = recognize_all_langs_rgba(&rgba);
        extract_filtered_box_sets(&results, sc, WIN_BOX_PAD)
    }
}

pub(super) fn run_windows_ocr(path: &PathBuf) -> Option<String> {
    win_ocr::ocr_file(path)
}

pub(super) fn run_windows_ocr_lines(path: &PathBuf) -> Option<(Vec<OcrBlock>, u32, u32)> {
    win_ocr::ocr_file_lines(path)
}

pub(super) fn run_windows_ocr_boxes_rgb(rgb: &RgbImage, scale: u32) -> Vec<Vec<OcrBox>> {
    win_ocr::ocr_boxes_from_rgb(rgb, scale)
}

pub(super) fn run_windows_ocr_boxes_gray(gray: &GrayImage, scale: i32) -> Vec<Vec<OcrBox>> {
    win_ocr::ocr_boxes_from_gray(gray, scale)
}


pub(super) mod win_snip {
    use image::RgbImage;
    use std::path::PathBuf;
    use std::sync::Once;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, DeleteDC,
        DeleteObject, EndPaint, GetDC, GetDIBits, InvalidateRect, LineTo, MoveToEx, ReleaseDC,
        SelectObject, SetDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
        HDC, PAINTSTRUCT, PS_SOLID, SRCCOPY,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_LWIN,
        VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage,
        RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, TranslateMessage, GWLP_USERDATA, HWND_TOPMOST, IDC_CROSS, MSG,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SWP_SHOWWINDOW, SW_SHOW, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_TIMER, WNDCLASSEXW,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };

    const CLASS_NAME: &[u16] = &[
        b'H' as u16, b'o' as u16, b'v' as u16, b'e' as u16, b'r' as u16, b'D' as u16, b'i' as u16,
        b'c' as u16, b't' as u16, b'S' as u16, b'n' as u16, b'i' as u16, b'p' as u16, 0,
    ];

    struct SnipState {
        vw: i32,
        vh: i32,
        orig_dc: HDC,
        dim_dc: HDC,
        back_dc: HDC,
        dragging: bool,
        start_x: i32,
        start_y: i32,
        cur_x: i32,
        cur_y: i32,
        selected: Option<(i32, i32, i32, i32)>,
    }

    unsafe extern "system" fn snip_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SnipState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let st = &mut *ptr;

        match msg {
            WM_ERASEBKGND => 1,
            WM_KEYDOWN => {
                if wparam == VK_ESCAPE as usize {
                    DestroyWindow(hwnd);
                    return 0;
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_RBUTTONDOWN | WM_TIMER => {
                DestroyWindow(hwnd);
                0
            }
            WM_LBUTTONDOWN => {
                let x = (lparam as u32 & 0xFFFF) as i16 as i32;
                let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                st.dragging = true;
                st.start_x = x;
                st.start_y = y;
                st.cur_x = x;
                st.cur_y = y;
                SetCapture(hwnd);
                InvalidateRect(hwnd, std::ptr::null(), 0);
                0
            }
            WM_MOUSEMOVE => {
                if st.dragging {
                    st.cur_x = (lparam as u32 & 0xFFFF) as i16 as i32;
                    st.cur_y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                0
            }
            WM_LBUTTONUP => {
                if st.dragging {
                    st.dragging = false;
                    ReleaseCapture();
                    let x0 = st.start_x.min(st.cur_x).clamp(0, st.vw);
                    let y0 = st.start_y.min(st.cur_y).clamp(0, st.vh);
                    let x1 = st.start_x.max(st.cur_x).clamp(0, st.vw);
                    let y1 = st.start_y.max(st.cur_y).clamp(0, st.vh);
                    if x1 - x0 >= 8 && y1 - y0 >= 8 {
                        st.selected = Some((x0, y0, x1, y1));
                    }
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                BitBlt(st.back_dc, 0, 0, st.vw, st.vh, st.dim_dc, 0, 0, SRCCOPY);
                if st.dragging {
                    let x0 = st.start_x.min(st.cur_x).clamp(0, st.vw);
                    let y0 = st.start_y.min(st.cur_y).clamp(0, st.vh);
                    let x1 = st.start_x.max(st.cur_x).clamp(0, st.vw);
                    let y1 = st.start_y.max(st.cur_y).clamp(0, st.vh);
                    let w = x1 - x0;
                    let h = y1 - y0;
                    if w > 0 && h > 0 {
                        BitBlt(st.back_dc, x0, y0, w, h, st.orig_dc, x0, y0, SRCCOPY);
                        // Blue selection border (#3B82F6 -> BGR 0x00F6823B)
                        let pen = CreatePen(PS_SOLID, 2, 0x00F6_823B);
                        if !pen.is_null() {
                            let old_pen = SelectObject(st.back_dc, pen as _);
                            MoveToEx(st.back_dc, x0, y0, std::ptr::null_mut());
                            LineTo(st.back_dc, x1, y0);
                            LineTo(st.back_dc, x1, y1);
                            LineTo(st.back_dc, x0, y1);
                            LineTo(st.back_dc, x0, y0);
                            SelectObject(st.back_dc, old_pen);
                            DeleteObject(pen as _);
                        }
                    }
                }
                BitBlt(hdc, 0, 0, st.vw, st.vh, st.back_dc, 0, 0, SRCCOPY);
                EndPaint(hwnd, &ps);
                0
            }
            WM_DESTROY => {
                KillTimer(hwnd, 1);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn wait_modifiers_released() {
        let deadline = Instant::now() + Duration::from_millis(350);
        let mods = [
            VK_CONTROL as i32,
            VK_MENU as i32,
            VK_SHIFT as i32,
            VK_LWIN as i32,
            VK_RWIN as i32,
        ];
        while Instant::now() < deadline {
            let any_down = mods
                .iter()
                .any(|&vk| (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0);
            if !any_down {
                return;
            }
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    pub fn capture_area() -> Option<(PathBuf, [i32; 4])> {
        wait_modifiers_released();

        unsafe {
            static REG: Once = Once::new();
            REG.call_once(|| {
                let mut wc: WNDCLASSEXW = std::mem::zeroed();
                wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
                wc.lpfnWndProc = Some(snip_wnd_proc);
                wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_CROSS);
                wc.lpszClassName = CLASS_NAME.as_ptr();
                RegisterClassExW(&wc);
            });

            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

            let hdc_screen = GetDC(std::ptr::null_mut());
            if hdc_screen.is_null() {
                return None;
            }

            let orig_dc = CreateCompatibleDC(hdc_screen);
            let dim_dc = CreateCompatibleDC(hdc_screen);
            let back_dc = CreateCompatibleDC(hdc_screen);
            let orig_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);
            let dim_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);
            let back_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);

            if orig_dc.is_null()
                || dim_dc.is_null()
                || back_dc.is_null()
                || orig_bmp.is_null()
                || dim_bmp.is_null()
                || back_bmp.is_null()
            {
                if !orig_bmp.is_null() { DeleteObject(orig_bmp as _); }
                if !dim_bmp.is_null() { DeleteObject(dim_bmp as _); }
                if !back_bmp.is_null() { DeleteObject(back_bmp as _); }
                if !orig_dc.is_null() { DeleteDC(orig_dc); }
                if !dim_dc.is_null() { DeleteDC(dim_dc); }
                if !back_dc.is_null() { DeleteDC(back_dc); }
                ReleaseDC(std::ptr::null_mut(), hdc_screen);
                return None;
            }

            let old_orig = SelectObject(orig_dc, orig_bmp as _);
            let old_dim = SelectObject(dim_dc, dim_bmp as _);
            let old_back = SelectObject(back_dc, back_bmp as _);

            BitBlt(orig_dc, 0, 0, vw, vh, hdc_screen, vx, vy, SRCCOPY);

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = vw;
            bmi.bmiHeader.biHeight = -vh; // top-down DIB
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let pixel_bytes = (vw as usize) * (vh as usize) * 4;
            let mut orig_bgra = vec![0u8; pixel_bytes];
            let got = GetDIBits(
                orig_dc,
                orig_bmp,
                0,
                vh as u32,
                orig_bgra.as_mut_ptr() as *mut _,
                &mut bmi,
                DIB_RGB_COLORS,
            );

            let mut dim_bgra = orig_bgra.clone();
            for px in dim_bgra.as_chunks_mut::<4>().0 {
                px[0] = ((px[0] as u16 * 165) >> 8) as u8;
                px[1] = ((px[1] as u16 * 165) >> 8) as u8;
                px[2] = ((px[2] as u16 * 165) >> 8) as u8;
            }
            SetDIBits(
                dim_dc,
                dim_bmp,
                0,
                vh as u32,
                dim_bgra.as_ptr() as *const _,
                &bmi,
                DIB_RGB_COLORS,
            );

            let mut state = SnipState {
                vw,
                vh,
                orig_dc,
                dim_dc,
                back_dc,
                dragging: false,
                start_x: 0,
                start_y: 0,
                cur_x: 0,
                cur_y: 0,
                selected: None,
            };

            if got != 0 {
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    CLASS_NAME.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP | WS_VISIBLE,
                    vx,
                    vy,
                    vw,
                    vh,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                if !hwnd.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut state as *mut SnipState) as isize);
                    ShowWindow(hwnd, SW_SHOW);
                    SetWindowPos(hwnd, HWND_TOPMOST, vx, vy, vw, vh, SWP_SHOWWINDOW);
                    SetForegroundWindow(hwnd);
                    SetFocus(hwnd);
                    SetTimer(hwnd, 1, 60_000, None);
                    InvalidateRect(hwnd, std::ptr::null(), 0);

                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }

            SelectObject(orig_dc, old_orig);
            SelectObject(dim_dc, old_dim);
            SelectObject(back_dc, old_back);
            DeleteObject(orig_bmp as _);
            DeleteObject(dim_bmp as _);
            DeleteObject(back_bmp as _);
            DeleteDC(orig_dc);
            DeleteDC(dim_dc);
            DeleteDC(back_dc);
            ReleaseDC(std::ptr::null_mut(), hdc_screen);

            let (x0, y0, x1, y1) = state.selected?;
            let cw = (x1 - x0) as u32;
            let ch = (y1 - y0) as u32;
            let mut rgb = Vec::with_capacity((cw as usize) * (ch as usize) * 3);
            let stride = (vw as usize) * 4;
            for y in y0..y1 {
                let row = (y as usize) * stride;
                for x in x0..x1 {
                    let off = row + (x as usize) * 4;
                    rgb.push(orig_bgra[off + 2]);
                    rgb.push(orig_bgra[off + 1]);
                    rgb.push(orig_bgra[off]);
                }
            }
            let img = RgbImage::from_raw(cw, ch, rgb)?;
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            img.save(&out).ok()?;
            Some((out, [vx + x0, vy + y0, x1 - x0, y1 - y0]))
        }
    }
}
