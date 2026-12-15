use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Manager};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::{is_single_word_query, remove_pdf_line_breaks};
use crate::platform::clipboard::write_clipboard;
use crate::platform::ocr::OcrBlock;
use crate::state::AppState;
use crate::window::{query_in_mini, resolve_dark, show_overlay_rect};

fn srgb_relative_luminance(r: u8, g: u8, b: u8) -> f64 {
    let to_lin = |c: u8| {
        let v = c as f64 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * to_lin(r) + 0.7152 * to_lin(g) + 0.0722 * to_lin(b)
}

/// Detect common OS / browser text-selection highlight blues (e.g. `#0078D7`, `#3390FF`, `#ACCEF7`)
/// so selection overlay background sampling avoids painting the overlay solid selection-blue.
fn is_selection_highlight_rgb(p: [u8; 3]) -> bool {
    let r = p[0] as i32;
    let g = p[1] as i32;
    let b = p[2] as i32;
    b >= 140 && b > r + 35 && b > g + 15
}

fn sample_subrect_border_color(
    rgb: &image::RgbImage,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
) -> (String, String, bool) {
    let (iw, ih) = rgb.dimensions();
    if iw == 0 || ih == 0 {
        return ("#ffffff".into(), "#0f172a".into(), false);
    }
    let x0 = (bx - 3).clamp(0, iw as i32 - 1) as u32;
    let y0 = (by - 3).clamp(0, ih as i32 - 1) as u32;
    let x1 = (bx + bw + 3).clamp(x0 as i32 + 1, iw as i32) as u32;
    let y1 = (by + bh + 3).clamp(y0 as i32 + 1, ih as i32) as u32;
    let sub = image::imageops::crop_imm(rgb, x0, y0, x1 - x0, y1 - y0).to_image();
    sample_rgb_border_color(&sub, false)
}

pub(super) fn sample_rgb_border_color(
    rgb: &image::RgbImage,
    filter_selection_blue: bool,
) -> (String, String, bool) {
    let fallback = ("#ffffff".to_string(), "#0f172a".to_string(), false);
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return fallback;
    }
    // Quantize border pixels into 4-bit-per-channel color buckets and pick the dominant
    // background cluster (avoids synthesizing fake colors from independent R/G/B medians).
    let mut all_buckets: std::collections::HashMap<u16, (u32, u64, u64, u64)> =
        std::collections::HashMap::new();
    let mut clean_buckets: std::collections::HashMap<u16, (u32, u64, u64, u64)> =
        std::collections::HashMap::new();
    let mut push_px = |p: [u8; 3]| {
        let key =
            (((p[0] >> 4) as u16) << 8) | (((p[1] >> 4) as u16) << 4) | ((p[2] >> 4) as u16);
        let e = all_buckets.entry(key).or_insert((0, 0, 0, 0));
        e.0 += 1;
        e.1 += p[0] as u64;
        e.2 += p[1] as u64;
        e.3 += p[2] as u64;
        if !filter_selection_blue || !is_selection_highlight_rgb(p) {
            let ce = clean_buckets.entry(key).or_insert((0, 0, 0, 0));
            ce.0 += 1;
            ce.1 += p[0] as u64;
            ce.2 += p[1] as u64;
            ce.3 += p[2] as u64;
        }
    };
    let step_x = (w / 60).max(1);
    let step_y = (h / 40).max(1);
    for y in [0, 1.min(h - 1), h.saturating_sub(2), h - 1] {
        let mut x = 0;
        while x < w {
            push_px(rgb.get_pixel(x, y).0);
            x += step_x;
        }
    }
    for x in [0, 1.min(w - 1), w.saturating_sub(2), w - 1] {
        let mut y = 0;
        while y < h {
            push_px(rgb.get_pixel(x, y).0);
            y += step_y;
        }
    }
    let chosen = if filter_selection_blue && !clean_buckets.is_empty() {
        clean_buckets.into_iter().max_by_key(|(_, v)| v.0)
    } else {
        all_buckets.into_iter().max_by_key(|(_, v)| v.0)
    };
    let Some((_, (cnt, sr, sg, sb))) = chosen else {
        return fallback;
    };
    if cnt == 0 {
        return fallback;
    }
    let r = (sr / cnt as u64) as u8;
    let g = (sg / cnt as u64) as u8;
    let b = (sb / cnt as u64) as u8;
    // Choose foreground with higher WCAG 2.1 contrast ratio against sampled background
    let bg_lum = srgb_relative_luminance(r, g, b);
    let light_fg_lum = srgb_relative_luminance(0xf1, 0xf5, 0xf9);
    let dark_fg_lum = srgb_relative_luminance(0x0f, 0x17, 0x2a);
    let contrast_light = (light_fg_lum.max(bg_lum) + 0.05) / (light_fg_lum.min(bg_lum) + 0.05);
    let contrast_dark = (dark_fg_lum.max(bg_lum) + 0.05) / (dark_fg_lum.min(bg_lum) + 0.05);
    let is_dark = contrast_light >= contrast_dark;
    let bg = format!("#{r:02x}{g:02x}{b:02x}");
    let fg = if is_dark {
        "#f1f5f9".to_string()
    } else {
        "#0f172a".to_string()
    };
    (bg, fg, is_dark)
}

fn strip_leading_pos_tag(s: &str) -> (&str, bool) {
    let t = s.trim();
    const POS_TAGS: &[&str] = &[
        "n.", "v.", "vt.", "vi.", "adj.", "adv.", "prep.", "conj.", "pron.", "art.", "num.",
        "int.", "aux.", "abbr.", "pl.", "det.", "a.",
    ];
    let lower = t.to_ascii_lowercase();
    for tag in POS_TAGS {
        if lower.starts_with(tag) {
            let rest = t[tag.len()..].trim_start();
            if !rest.is_empty() {
                return (rest, true);
            }
        }
    }
    (t, false)
}

fn extract_concise_word_meaning(raw: &str) -> String {
    let (without_pos, _) = strip_leading_pos_tag(raw);
    for seg in without_pos.split(['\n', '；', ';', '，', ',', '、']) {
        let mut s = seg.trim();
        while s.starts_with('（') || s.starts_with('(') {
            if let Some(end) = s.find(['）', ')']) {
                s = s[end + s[end..].chars().next().map(|c| c.len_utf8()).unwrap_or(1)..].trim();
            } else {
                break;
            }
        }
        if let Some(idx) = s.find(['（', '(']) {
            let before = s[..idx].trim();
            if !before.is_empty() {
                s = before;
            }
        }
        if !s.is_empty() {
            return s.to_string();
        }
    }
    without_pos.trim().to_string()
}

fn format_translation_text(source: &str, res: &crate::services::TranslationResult) -> Option<String> {
    if res.error.is_some() {
        return None;
    }
    let is_word = is_single_word_query(source);
    if !res.translated_text.trim().is_empty() {
        let raw = res.translated_text.trim();
        let (_, has_pos) = strip_leading_pos_tag(raw);
        if is_word || has_pos {
            let concise = extract_concise_word_meaning(raw);
            if !concise.is_empty() {
                return Some(concise);
            }
        }
        return Some(raw.to_string());
    }
    if !res.parts.is_empty() {
        for p in &res.parts {
            for m in &p.means {
                let first = extract_concise_word_meaning(m);
                if !first.is_empty() {
                    return Some(first);
                }
            }
        }
    }
    None
}

async fn translate_fastest_race(
    engine: std::sync::Arc<crate::services::ServiceEngine>,
    cfg: std::sync::Arc<crate::core::config::AppConfig>,
    seq: u64,
    text: String,
    from_lang: String,
    target: String,
) -> (String, Option<String>) {
    let is_word = is_single_word_query(&text);
    let is_dict_only = |id: &str| matches!(id, "bing_dict" | "freedict");
    let is_dict_like = |id: &str| matches!(id, "bing_dict" | "freedict" | "youdao");

    let mut candidates: Vec<String> = cfg
        .service_order
        .iter()
        .filter(|id| {
            !(if is_word { is_dict_like(id) } else { is_dict_only(id) })
                && cfg
                    .services
                    .get(*id)
                    .map(|s| s.enabled && s.auto_translate)
                    .unwrap_or(false)
        })
        .take(3)
        .cloned()
        .collect();
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| {
                !is_dict_only(id)
                    && cfg
                        .services
                        .get(*id)
                        .map(|s| s.enabled && s.auto_translate)
                        .unwrap_or(false)
            })
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| {
                !is_dict_only(id)
                    && cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false)
            })
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| {
                cfg.services
                    .get(*id)
                    .map(|s| {
                        s.enabled
                            && if is_word { s.query_word } else { s.query_sentence }
                    })
                    .unwrap_or(false)
            })
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates.push("google".into());
    }

    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<Result<String, String>>(candidates.len().max(1));
    let total = candidates.len();
    let mut handles: Vec<tauri::async_runtime::JoinHandle<()>> = Vec::with_capacity(total);
    for sid in candidates {
        let eng = engine.clone();
        let c = cfg.clone();
        let t = text.clone();
        let src_lang = from_lang.clone();
        let tgt = target.clone();
        let tx_c = tx.clone();
        handles.push(tauri::async_runtime::spawn(async move {
            let res = eng
                .translate_one(seq, &sid, &c, &t, &src_lang, &tgt, false, |_| {})
                .await;
            let msg = match format_translation_text(&t, &res) {
                Some(ok) => Ok(ok),
                None => Err(res.error.unwrap_or_else(|| "翻译失败".into())),
            };
            let _ = tx_c.send(msg).await;
        }));
    }
    drop(tx);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut last_err: Option<String> = None;
    for _ in 0..total {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(Ok(translated))) => {
                for h in handles {
                    h.abort();
                }
                return (translated, None);
            }
            Ok(Some(Err(e))) => last_err = Some(e),
            _ => break,
        }
    }
    for h in handles {
        h.abort();
    }
    (
        last_err.clone().unwrap_or_else(|| "翻译超时".into()),
        last_err.or_else(|| Some("翻译超时".into())),
    )
}

fn has_translatable_chars(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic())
}

/// Strip WinRT/Tesseract radio-button & checkbox OCR artifacts (e.g. `C) Small`,
/// `O Standard`, `O Large`, `o Light`, `O Dark`) from short single-line UI labels so
/// translation engines don't translate `O` as "氧" or `o` as "哦".
pub(super) fn strip_ui_bullet_ocr_artifacts(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() > 48 || t.contains('\n') {
        return t.to_string();
    }
    for prefix in ["C) ", "c) ", "O) ", "o) ", "0) ", "() ", "[] ", "[ ] "] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let rest = rest.trim_start();
            if rest.chars().next().map(|c| c.is_alphabetic()).unwrap_or(false) {
                return rest.to_string();
            }
        }
    }
    let mut parts = t.split_whitespace();
    if let (Some(first), Some(second)) = (parts.next(), parts.next()) {
        let word_count = 2 + parts.count();
        let is_radio_glyph = matches!(
            first,
            "O" | "o" | "0" | "○" | "●" | "◎" | "◉" | "◯" | "☐" | "☑" | "□" | "■" | "©" | "®"
        );
        let second_is_cap_label = second
            .chars()
            .next()
            .map(|c| c.is_ascii_uppercase())
            .unwrap_or(false)
            && second.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2;
        if is_radio_glyph && second_is_cap_label && word_count <= 4 {
            if let Some(idx) = t.find(second) {
                return t[idx..].trim().to_string();
            }
        }
    }
    t.to_string()
}

/// Trim slight padding overlaps between adjacent overlay blocks without ever chopping
/// a tall paragraph vertically when a side-column caption or nested box sits beside it.
pub(super) fn clamp_overlay_rects(
    raw_rects: &mut [(f64, f64, f64, f64)],
    orig_rects: &[(f64, f64, f64, f64)],
) {
    for i in 0..raw_rects.len() {
        for j in (i + 1)..raw_rects.len() {
            let (ax, ay, aw, ah) = raw_rects[i];
            let (bx, by, bw, bh) = raw_rects[j];
            let ox = (ax + aw).min(bx + bw) - ax.max(bx);
            let oy = (ay + ah).min(by + bh) - ay.max(by);
            if ox <= 0.001 || oy <= 0.001 {
                continue;
            }
            let min_w = aw.min(bw).max(1e-6);
            let min_h = ah.min(bh).max(1e-6);
            let rx_ov = ox / min_w;
            let ry_ov = oy / min_h;

            if ry_ov < 0.45 && rx_ov >= 0.45 {
                // Vertically adjacent blocks in the same column: split gently along their horizontal boundary
                // without shrinking either block past 85% of its original unpadded OCR height.
                let (_, oay, _, oah) = orig_rects[i];
                let (_, oby, _, obh) = orig_rects[j];
                if ay <= by {
                    let mid = (ay + ah + by) * 0.5;
                    raw_rects[i].3 = (mid - ay).max(oah * 0.85).max(0.012);
                    let max_new_by = oby + obh * 0.15;
                    let new_by = mid.max(by).min(max_new_by);
                    raw_rects[j].3 = ((by + bh) - new_by).max(obh * 0.85).max(0.012);
                    raw_rects[j].1 = new_by;
                } else {
                    let mid = (by + bh + ay) * 0.5;
                    raw_rects[j].3 = (mid - by).max(obh * 0.85).max(0.012);
                    let max_new_ay = oay + oah * 0.15;
                    let new_ay = mid.max(ay).min(max_new_ay);
                    raw_rects[i].3 = ((ay + ah) - new_ay).max(oah * 0.85).max(0.012);
                    raw_rects[i].1 = new_ay;
                }
            } else if rx_ov < 0.45 {
                // Side-by-side blocks (e.g. main article paragraph + right figure caption):
                // trim ONLY horizontally along the shared side edge so vertical bounds stay intact.
                let (oax, _, oaw, _) = orig_rects[i];
                let (obx, _, obw, _) = orig_rects[j];
                if ax <= bx {
                    let mid = (ax + aw + bx) * 0.5;
                    raw_rects[i].2 = (mid - ax).max(oaw * 0.85).max(0.015);
                    let max_new_bx = obx + obw * 0.15;
                    let new_bx = mid.max(bx).min(max_new_bx);
                    raw_rects[j].2 = ((bx + bw) - new_bx).max(obw * 0.85).max(0.015);
                    raw_rects[j].0 = new_bx;
                } else {
                    let mid = (bx + bw + ax) * 0.5;
                    raw_rects[j].2 = (mid - bx).max(obw * 0.85).max(0.015);
                    let max_new_ax = oax + oaw * 0.15;
                    let new_ax = mid.max(ax).min(max_new_ax);
                    raw_rects[i].2 = ((ax + aw) - new_ax).max(oaw * 0.85).max(0.015);
                    raw_rects[i].0 = new_ax;
                }
            }
        }
    }
}

fn count_cjk_and_latin(s: &str) -> (usize, usize) {
    let mut cjk = 0usize;
    let mut latin = 0usize;
    for ch in s.chars() {
        let cp = ch as u32;
        if (0x4E00..=0x9FFF).contains(&cp) || (0x3400..=0x4DBF).contains(&cp) {
            cjk += 1;
        } else if ch.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    (cjk, latin)
}

fn resolve_overlay_block_langs(
    block_text: &str,
    page_is_mostly_english: bool,
) -> Option<(&'static str, String)> {
    let (cjk, latin) = count_cjk_and_latin(block_text);
    if page_is_mostly_english {
        if cjk > 0 && latin < 3 {
            return None;
        }
        if latin >= 3 {
            return Some(("en", "zh-CN".into()));
        }
    }
    let detected = detect_language(block_text);
    let target = resolve_target_language(detected, "auto");
    Some((detected, target))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_ocr_blocks_overlay(
    app: &AppHandle,
    full_original: String,
    blocks: Vec<OcrBlock>,
    img_w: u32,
    img_h: u32,
    rgb_opt: Option<image::RgbImage>,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
) {
    let st = app.state::<AppState>();
    let seq = st.overlay.seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay.pinned.store(false, Ordering::SeqCst);

    let cfg = st.config_snapshot();
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;

    let (total_cjk, total_latin) = count_cjk_and_latin(&full_original);
    let page_is_mostly_english = total_latin >= 12 && total_latin * 2 >= total_cjk * 3;

    let mut raw_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut orig_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut block_meta: Vec<(usize, String, String, bool, String, usize)> = Vec::new();
    let mut work_items: Vec<(usize, String, String, String, bool, usize)> = Vec::new();

    for b in blocks.iter() {
        if work_items.len() >= 140 {
            break;
        }
        let mut cleaned = if cfg.auto_remove_line_breaks && b.text.contains('\n') {
            remove_pdf_line_breaks(&b.text)
        } else {
            b.text.trim().to_string()
        };
        if b.line_count <= 1 {
            cleaned = strip_ui_bullet_ocr_artifacts(&cleaned);
        }
        if !has_translatable_chars(&cleaned) {
            continue;
        }
        let Some((from_lang, target)) =
            resolve_overlay_block_langs(&cleaned, page_is_mostly_english)
        else {
            continue;
        };
        let idx = work_items.len();
        let (bg, fg, dark) = rgb_opt
            .as_ref()
            .map(|rgb| sample_subrect_border_color(rgb, b.x, b.y, b.w, b.h))
            .unwrap_or_else(|| ("#ffffff".into(), "#0f172a".into(), false));

        let ox = (b.x as f64 / iw).clamp(0.0, 0.99);
        let oy = (b.y as f64 / ih).clamp(0.0, 0.99);
        let ow = (b.w as f64 / iw).clamp(0.015, 1.0 - ox);
        let oh = (b.h as f64 / ih).clamp(0.012, 1.0 - oy);

        let pad_x = (4.0 / iw).min(0.015);
        let pad_y = (2.5 / ih).min(0.012);
        let nx = (ox - pad_x).clamp(0.0, 0.985);
        let ny = (oy - pad_y).clamp(0.0, 0.985);
        let nw = (ow + pad_x * 2.0).clamp(0.02, 1.0 - nx);
        let nh = (oh + pad_y * 2.0).clamp(0.015, 1.0 - ny);
        let est_lines = b.line_count.max(b.text.lines().count()).max(1);

        orig_rects.push((ox, oy, ow, oh));
        raw_rects.push((nx, ny, nw, nh));
        block_meta.push((idx, bg, fg, dark, cleaned.clone(), est_lines));
        work_items.push((idx, cleaned, from_lang.to_string(), target, dark, est_lines));
    }

    clamp_overlay_rects(&mut raw_rects, &orig_rects);

    let styled_blocks: Vec<serde_json::Value> = block_meta
        .into_iter()
        .zip(raw_rects)
        .map(|((idx, bg, fg, dark, original, est_lines), (nx, ny, nw, nh))| {
            serde_json::json!({
                "idx": idx,
                "x": nx,
                "y": ny,
                "w": nw,
                "h": nh,
                "lines": est_lines,
                "bg": bg,
                "fg": fg,
                "dark": dark,
                "original": original,
                "text": "",
                "loading": true,
            })
        })
        .collect();

    if work_items.is_empty() {
        query_in_mini(app, &full_original);
        return;
    }

    let overall_dark = work_items.first().map(|w| w.4).unwrap_or(false);
    let layout = show_overlay_rect(app, rx, ry, rw, rh);
    crate::window::emit_overlay_state(
        app,
        serde_json::json!({
            "state": "blocks",
            "seq": seq,
            "dark": overall_dark,
            "original": full_original,
            "content": {
                "x": layout.content_x,
                "y": layout.content_y,
                "w": layout.content_w,
                "h": layout.content_h,
            },
            "tools_pos": layout.tools_pos,
            "blocks": styled_blocks,
        }),
    );

    type BatchGroup = (String, String, Vec<(usize, String)>);
    let mut batches: Vec<BatchGroup> = Vec::new();
    for (idx, text, from_lang, target, _, est_lines) in work_items {
        let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let is_short_single = est_lines <= 1 && single_line.chars().count() <= 100;
        let need_new = if !is_short_single {
            true
        } else {
            match batches.last() {
                None => true,
                Some((last_from, last_tgt, items)) => {
                    *last_from != from_lang
                        || *last_tgt != target
                        || items.len() >= 8
                        || items.first().map(|(_, s)| s.chars().count() > 100).unwrap_or(false)
                        || items.iter().map(|(_, s)| s.chars().count() + 1).sum::<usize>()
                            + single_line.chars().count()
                            > 900
                }
            }
        };
        if need_new {
            batches.push((from_lang, target, vec![(idx, single_line)]));
        } else if let Some((_, _, items)) = batches.last_mut() {
            items.push((idx, single_line));
        }
    }

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(4));
    let mut futs = Vec::with_capacity(batches.len());
    for (from_lang, target, items) in batches {
        let app_c = app.clone();
        let eng = st.engine.clone();
        let c = cfg.clone();
        let sem_c = sem.clone();
        futs.push(async move {
            let mut results: Vec<(usize, String)> = Vec::with_capacity(items.len());
            if items.len() == 1 {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                let (idx, text) = items.into_iter().next().unwrap();
                let (translated, err) =
                    translate_fastest_race(eng, c, seq, text, from_lang, target).await;
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                crate::window::emit_overlay_block_update(
                    &app_c,
                    serde_json::json!({
                        "seq": seq,
                        "idx": idx,
                        "text": translated,
                        "error": err,
                    }),
                );
                if err.is_none() {
                    results.push((idx, translated));
                }
                return results;
            }

            let joined = items
                .iter()
                .map(|(_, s)| s.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let batch_res = {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                translate_fastest_race(
                    eng.clone(),
                    c.clone(),
                    seq,
                    joined,
                    from_lang.clone(),
                    target.clone(),
                )
                .await
            };
            if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                return results;
            }

            if batch_res.1.is_none() {
                let lines: Vec<&str> = batch_res
                    .0
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                if lines.len() == items.len() {
                    for ((idx, src), line) in items.into_iter().zip(lines) {
                        let (_, has_pos) = strip_leading_pos_tag(line);
                        let line_s = if is_single_word_query(&src) || has_pos {
                            extract_concise_word_meaning(line)
                        } else {
                            line.to_string()
                        };
                        crate::window::emit_overlay_block_update(
                            &app_c,
                            serde_json::json!({
                                "seq": seq,
                                "idx": idx,
                                "text": line_s,
                                "error": serde_json::Value::Null,
                            }),
                        );
                        results.push((idx, line_s));
                    }
                    return results;
                }
            }

            for (idx, text) in items {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    break;
                }
                let (translated, err) = translate_fastest_race(
                    eng.clone(),
                    c.clone(),
                    seq,
                    text,
                    from_lang.clone(),
                    target.clone(),
                )
                .await;
                if app_c.state::<AppState>().overlay.seq.load(Ordering::SeqCst) != seq {
                    break;
                }
                crate::window::emit_overlay_block_update(
                    &app_c,
                    serde_json::json!({
                        "seq": seq,
                        "idx": idx,
                        "text": translated,
                        "error": err,
                    }),
                );
                if err.is_none() {
                    results.push((idx, translated));
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            results
        });
    }
    let done: Vec<(usize, String)> = futures_util::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect();
    if cfg.auto_copy_translation && st.overlay.seq.load(Ordering::SeqCst) == seq {
        let mut sorted = done;
        sorted.sort_by_key(|(idx, _)| *idx);
        let all_txt = sorted
            .into_iter()
            .filter(|(_, t)| !t.is_empty())
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join("\n");
        if !all_txt.is_empty() {
            drop(tokio::task::spawn_blocking(move || write_clipboard(&all_txt)));
        }
    }
}

/// Show an in-place background-matched translation overlay directly over the selected text.
pub async fn show_selection_overlay(
    app: &AppHandle,
    text: String,
    rect_opt: Option<[i32; 4]>,
) {
    let cursor = tokio::task::spawn_blocking(crate::platform::cursor::probe_exact_cursor)
        .await
        .ok()
        .flatten();
    let (rx, ry, rw, rh, sw, sh) = if let Some([x, y, w, h]) = rect_opt {
        let (sw, sh) = cursor.map(|(_, _, sw, sh)| (sw, sh)).unwrap_or((1920, 1080));
        (x, y, w.clamp(48, 1200), h.clamp(24, 760), sw, sh)
    } else if let Some((cx, cy, sw, sh)) = cursor {
        let [ex, ey, ew, eh] = super::super::selection::estimate_selection_rect(cx, cy, &text);
        (ex, ey, ew, eh, sw, sh)
    } else {
        query_in_mini(app, &text);
        return;
    };

    let st = app.state::<AppState>();
    let seq = st.overlay.seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay.pinned.store(false, Ordering::SeqCst);
    let cfg = st.config_snapshot();

    let fallback_colors = || {
        if resolve_dark(&cfg) {
            ("#1a1e28".to_string(), "#f1f5f9".to_string(), true)
        } else {
            ("#ffffff".to_string(), "#0f172a".to_string(), false)
        }
    };
    // Expand sampling region outward by 8px on all sides and filter out OS/browser
    // selection-highlight blue so the overlay matches the true surrounding page background.
    let (bg, fg, dark) = if !st.capturer.needs_wayland_auth() {
        let pad = 8i32;
        if let Some((crop, _, _, _, _)) = st
            .capturer
            .capture_region(
                rx - pad,
                ry - pad,
                (rw + pad * 2).min(360),
                (rh + pad * 2).min(180),
                sw,
                sh,
            )
            .await
        {
            sample_rgb_border_color(&crop, true)
        } else {
            fallback_colors()
        }
    } else {
        fallback_colors()
    };

    let cleaned = if cfg.auto_remove_line_breaks && text.contains('\n') {
        remove_pdf_line_breaks(&text)
    } else {
        text.trim().to_string()
    };

    let layout = show_overlay_rect(app, rx, ry, rw, rh);
    crate::window::emit_overlay_state(
        app,
        serde_json::json!({
            "state": "blocks",
            "seq": seq,
            "dark": dark,
            "original": cleaned,
            "content": {
                "x": layout.content_x,
                "y": layout.content_y,
                "w": layout.content_w,
                "h": layout.content_h,
            },
            "tools_pos": layout.tools_pos,
            "blocks": [{
                "idx": 0,
                "x": 0.0,
                "y": 0.0,
                "w": 1.0,
                "h": 1.0,
                "bg": bg,
                "fg": fg,
                "dark": dark,
                "original": cleaned,
                "text": "",
                "loading": true,
            }],
        }),
    );

    let detected = detect_language(&cleaned);
    let target = resolve_target_language(detected, "auto");
    let (translated, err) = translate_fastest_race(
        st.engine.clone(),
        cfg.clone(),
        seq,
        cleaned,
        detected.to_string(),
        target,
    )
    .await;
    if st.overlay.seq.load(Ordering::SeqCst) != seq {
        return;
    }
    if cfg.auto_copy_translation && err.is_none() && !translated.is_empty() {
        let cp = translated.clone();
        drop(tokio::task::spawn_blocking(move || write_clipboard(&cp)));
    }
    crate::window::emit_overlay_block_update(
        app,
        serde_json::json!({
            "seq": seq,
            "idx": 0,
            "text": translated,
            "error": err,
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concise_word_meaning_strips_pos_and_extra_defs() {
        assert_eq!(
            extract_concise_word_meaning(
                "n. 建议；提议；意见（suggestion 的复数）；（标牌用语）意见箱"
            ),
            "建议"
        );
        assert_eq!(extract_concise_word_meaning("adv. 容易地，轻易地"), "容易地");
        assert_eq!(extract_concise_word_meaning("v. 较高；偏高"), "较高");
        assert_eq!(extract_concise_word_meaning("（美）地铁；地下通道"), "地铁");
    }

    #[test]
    fn overlay_langs_handles_mixed_cjk_and_english_pages() {
        assert_eq!(resolve_overlay_block_langs("提示", true), None);
        assert_eq!(
            resolve_overlay_block_langs("步骤1: Click here to continue", true),
            Some(("en", "zh-CN".into()))
        );
        assert_eq!(
            resolve_overlay_block_langs("这是一段中文说明", false),
            Some(("zh-CN", "en".into()))
        );
    }

    #[test]
    fn selection_border_sampler_ignores_blue_selection_highlight() {
        // White page with mostly selection-blue border pixels and some white outer margin
        let mut img = image::RgbImage::from_pixel(40, 24, image::Rgb([0x33, 0x90, 0xff]));
        for x in 0..40 {
            img.put_pixel(x, 0, image::Rgb([250, 250, 250]));
        }
        let (bg, _, is_dark) = sample_rgb_border_color(&img, true);
        assert!(!is_dark);
        assert_eq!(bg, "#fafafa");
    }

    #[test]
    fn strip_ui_bullet_ocr_artifacts_cleans_radio_labels_only() {
        assert_eq!(strip_ui_bullet_ocr_artifacts("C) Small"), "Small");
        assert_eq!(strip_ui_bullet_ocr_artifacts("O Standard"), "Standard");
        assert_eq!(strip_ui_bullet_ocr_artifacts("O Large"), "Large");
        assert_eq!(strip_ui_bullet_ocr_artifacts("o Light"), "Light");
        assert_eq!(strip_ui_bullet_ocr_artifacts("O Dark"), "Dark");
        assert_eq!(strip_ui_bullet_ocr_artifacts("0 Wide"), "Wide");
        assert_eq!(strip_ui_bullet_ocr_artifacts("C) Automatic"), "Automatic");
        // Must never strip real English prose
        assert_eq!(strip_ui_bullet_ocr_artifacts("A wiki is a publication"), "A wiki is a publication");
        assert_eq!(strip_ui_bullet_ocr_artifacts("I am testing"), "I am testing");
    }

    #[test]
    fn clamp_overlay_rects_never_chops_tall_paragraph_beside_caption() {
        // Tall main article paragraph beside a right-column figure caption with slight horizontal overlap
        let orig = vec![
            (0.17, 0.45, 0.42, 0.35), // paragraph
            (0.57, 0.54, 0.25, 0.04), // right caption
        ];
        let mut raw = vec![
            (0.16, 0.44, 0.44, 0.37),
            (0.56, 0.53, 0.27, 0.06),
        ];
        clamp_overlay_rects(&mut raw, &orig);
        // Paragraph vertical height must stay completely untouched!
        assert!((raw[0].1 - 0.44).abs() < 1e-6);
        assert!((raw[0].3 - 0.37).abs() < 1e-6);
        // Caption must NOT be pushed vertically downward!
        assert!((raw[1].1 - 0.53).abs() < 1e-6);
        assert!((raw[1].3 - 0.06).abs() < 1e-6);
        // Horizontal boundary trimmed cleanly instead
        assert!(raw[0].0 + raw[0].2 <= raw[1].0 + 1e-6);
    }
}
