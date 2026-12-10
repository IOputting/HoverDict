use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::{is_single_word_query, remove_pdf_line_breaks};
#[cfg(target_os = "linux")]
use crate::core::text::encode_base64;
use crate::platform::clipboard::write_clipboard;
#[cfg(target_os = "linux")]
use crate::platform::cursor::probe_exact_cursor;
#[cfg(target_os = "linux")]
use crate::platform::ocr::CapturedArea;
use crate::platform::ocr::{capture_interactive_area, ocr_image_blocks, ocr_image_file, OcrBlock};
use crate::platform::send_notification;
use crate::state::AppState;
use crate::window::{hide_mini, query_in_mini, resolve_dark, show_overlay_rect};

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
    sample_rgb_border_color(&sub)
}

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

fn sample_rgb_border_color(rgb: &image::RgbImage) -> (String, String, bool) {
    let fallback = ("#ffffff".to_string(), "#0f172a".to_string(), false);
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return fallback;
    }
    // Quantize border pixels into 4-bit-per-channel color buckets and pick the dominant
    // background cluster (avoids synthesizing fake colors from independent R/G/B medians).
    let mut buckets: std::collections::HashMap<u16, (u32, u64, u64, u64)> =
        std::collections::HashMap::new();
    let mut push_px = |p: [u8; 3]| {
        let key = (((p[0] >> 4) as u16) << 8) | (((p[1] >> 4) as u16) << 4) | ((p[2] >> 4) as u16);
        let e = buckets.entry(key).or_insert((0, 0, 0, 0));
        e.0 += 1;
        e.1 += p[0] as u64;
        e.2 += p[1] as u64;
        e.3 += p[2] as u64;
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
    let Some((_, (cnt, sr, sg, sb))) = buckets.into_iter().max_by_key(|(_, v)| v.0) else {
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
#[cfg(target_os = "linux")]
pub fn destroy_all_snip_windows(app: &AppHandle) {
    let labels: Vec<String> = app
        .webview_windows()
        .keys()
        .filter(|k| k.starts_with("snip"))
        .cloned()
        .collect();
    for lbl in labels {
        if let Some(w) = app.get_webview_window(&lbl) {
            let _ = w.destroy();
        }
    }
}

#[cfg(target_os = "linux")]
pub fn present_snip_window(w: &tauri::WebviewWindow, geom: Option<crate::state::SnipGeom>) {
    if let Some(g) = geom {
        let (lx, ly, lw_raw, lh_raw) =
            crate::window::phys_to_gdk_logical(w.app_handle(), g.x, g.y, g.w, g.h);
        let lw = lw_raw.max(320);
        let lh = lh_raw.max(200);
        let _ = w.set_position(tauri::PhysicalPosition::new(g.x, g.y));
        let _ = w.set_size(tauri::PhysicalSize::new(
            g.w.max(320) as u32,
            g.h.max(200) as u32,
        ));
        if let Ok(gtk_win) = w.gtk_window() {
            use gdk::prelude::MonitorExt;
            use gtk::prelude::GtkWindowExt;
            gtk_win.move_(lx, ly);
            gtk_win.resize(lw, lh);
            let _ = w.show();
            // Pin fullscreen to the exact GDK monitor matching (lx, ly, lw, lh) so multi-monitor
            // GNOME Wayland never fullscreens both snip windows on the same display.
            let mut pinned = false;
            if let Some(display) = gdk::Display::default() {
                let n = display.n_monitors();
                let target_cx = lx + lw / 2;
                let target_cy = ly + lh / 2;
                let mut best_idx: Option<i32> = None;
                let mut best_dist = i64::MAX;
                for i in 0..n {
                    if let Some(mon) = display.monitor(i) {
                        let geo = mon.geometry();
                        let mx = geo.x();
                        let my = geo.y();
                        let mw = geo.width();
                        let mh = geo.height();
                        if target_cx >= mx
                            && target_cx < mx + mw
                            && target_cy >= my
                            && target_cy < my + mh
                        {
                            best_idx = Some(i);
                            break;
                        }
                        let dx = (target_cx - (mx + mw / 2)) as i64;
                        let dy = (target_cy - (my + mh / 2)) as i64;
                        let dist = dx * dx + dy * dy;
                        if dist < best_dist {
                            best_dist = dist;
                            best_idx = Some(i);
                        }
                    }
                }
                if let (Some(mon_idx), Some(screen)) = (best_idx, gtk_win.screen()) {
                    gtk_win.fullscreen_on_monitor(&screen, mon_idx);
                    pinned = true;
                }
            }
            if !pinned {
                let _ = w.set_fullscreen(true);
            }
            if g.has_cursor {
                let _ = w.set_focus();
            }
            return;
        }
    }
    let _ = w.show();
    let _ = w.set_fullscreen(true);
    if geom.map(|g| g.has_cursor).unwrap_or(false) {
        let _ = w.set_focus();
    }
}

/// Resolve a PipeWire monitor stream `(mx, my, mw, mh)` into the exact Tauri/XWayland
/// physical monitor rectangle `(phys_x, phys_y, phys_w, phys_h, scale)` so snip placement
/// and subsequent in-place overlay coordinates match 1:1 across multi-monitor & HiDPI setups.
#[cfg(target_os = "linux")]
fn resolve_pw_monitor_phys(
    app: &AppHandle,
    mx: i32,
    my: i32,
    mw: i32,
    mh: i32,
    frame_w: u32,
    frame_h: u32,
) -> (i32, i32, i32, i32, f64) {
    if let Ok(monitors) = app.available_monitors() {
        if !monitors.is_empty() {
            let mut best: Option<(i64, i32, i32, i32, i32, f64)> = None;
            for m in &monitors {
                let p = m.position();
                let s = m.size();
                let sf = m.scale_factor().max(0.5);
                let px = p.x;
                let py = p.y;
                let pw = s.width as i32;
                let ph = s.height as i32;
                // Compare PipeWire geom against both physical (scale=1) and logical (pos/sf, size/sf)
                let d_phys = (px - mx).abs() as i64
                    + (py - my).abs() as i64
                    + (pw - mw).abs() as i64
                    + (ph - mh).abs() as i64;
                let lx = (px as f64 / sf).round() as i32;
                let ly = (py as f64 / sf).round() as i32;
                let lw = (pw as f64 / sf).round() as i32;
                let lh = (ph as f64 / sf).round() as i32;
                let d_log = (lx - mx).abs() as i64
                    + (ly - my).abs() as i64
                    + (lw - mw).abs() as i64
                    + (lh - mh).abs() as i64;
                // Also reward matching the captured framebuffer dimensions
                let d_frame = (pw - frame_w as i32).abs() as i64 + (ph - frame_h as i32).abs() as i64;
                let score = d_phys.min(d_log) * 4 + d_frame;
                if best.map(|b| score < b.0).unwrap_or(true) {
                    best = Some((score, px, py, pw, ph, sf));
                }
            }
            if let Some((_, px, py, pw, ph, sf)) = best {
                return (px, py, pw, ph, sf);
            }
        }
    }
    (mx, my, mw.max(1), mh.max(1), 1.0)
}

#[cfg(target_os = "linux")]
async fn capture_via_pipewire_snip(app: &AppHandle) -> Option<Option<CapturedArea>> {
    static SNIP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let st = app.state::<AppState>();
    let (cx, cy, sw, sh) = tokio::task::spawn_blocking(probe_exact_cursor)
        .await
        .ok()
        .flatten()
        .unwrap_or((0, 0, 0, 0));
    let frames = st.capturer.grab_all_frames(sw, sh).await?;
    if frames.is_empty() {
        return None;
    }

    let data_urls: Vec<String> = tokio::task::spawn_blocking({
        let imgs: Vec<image::RgbImage> = frames.iter().map(|(f, _, _, _, _)| f.clone()).collect();
        move || {
            let mut out = vec![String::new(); imgs.len()];
            std::thread::scope(|s| {
                let handles: Vec<_> = imgs
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        s.spawn(move || {
                            let mut buf = std::io::Cursor::new(Vec::new());
                            let mut enc =
                                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 84);
                            let url = if enc.encode_image(f).is_ok() {
                                format!(
                                    "data:image/jpeg;base64,{}",
                                    encode_base64(&buf.into_inner())
                                )
                            } else {
                                String::new()
                            };
                            (i, url)
                        })
                    })
                    .collect();
                for h in handles {
                    if let Ok((i, url)) = h.join() {
                        out[i] = url;
                    }
                }
            });
            out
        }
    })
    .await
    .ok()?;
    if data_urls.iter().all(|u| u.is_empty()) {
        return None;
    }

    let seq = SNIP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut geoms: Vec<(String, crate::state::SnipGeom)> = frames
        .iter()
        .enumerate()
        .map(|(idx, (frame, mx, my, mw, mh))| {
            let (px, py, pw, ph, sf) =
                resolve_pw_monitor_phys(app, *mx, *my, *mw, *mh, frame.width(), frame.height());
            let has_cursor = cx >= px && cx < px + pw && cy >= py && cy < py + ph;
            (
                format!("snip-{seq}-{idx}"),
                crate::state::SnipGeom {
                    x: px,
                    y: py,
                    w: pw,
                    h: ph,
                    scale: sf,
                    has_cursor,
                },
            )
        })
        .collect();
    if !geoms.iter().any(|(_, g)| g.has_cursor) {
        if let Some((_, first)) = geoms.first_mut() {
            first.has_cursor = true;
        }
    }

    *st.snip_data_urls.lock_safe() = data_urls;
    {
        let mut gmap = st.snip_geoms.lock_safe();
        gmap.clear();
        for (lbl, g) in &geoms {
            gmap.insert(lbl.clone(), *g);
        }
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    *st.snip_tx.lock_safe() = Some(tx);

    let (built_tx, built_rx) = tokio::sync::oneshot::channel::<usize>();
    let app_w = app.clone();
    let geoms_c = geoms.clone();
    let _ = app.run_on_main_thread(move || {
        destroy_all_snip_windows(&app_w);
        let mut built_count = 0usize;
        for (lbl, g) in &geoms_c {
            let (lx, ly, lw, lh) =
                crate::window::phys_to_gdk_logical(&app_w, g.x, g.y, g.w, g.h);
            if tauri::WebviewWindowBuilder::new(
                &app_w,
                lbl,
                tauri::WebviewUrl::App(format!("index.html#{lbl}").into()),
            )
            .title("HoverDict Snip")
            .position(lx as f64, ly as f64)
            .inner_size(lw.max(320) as f64, lh.max(200) as f64)
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(g.has_cursor)
            .visible(false)
            .build()
            .is_ok()
            {
                built_count += 1;
            }
        }
        let _ = built_tx.send(built_count);
    });

    if built_rx.await.unwrap_or(0) == 0 {
        st.snip_tx.lock_safe().take();
        st.snip_data_urls.lock_safe().clear();
        st.snip_geoms.lock_safe().clear();
        return None;
    }

    let app_fb = app.clone();
    let geoms_fb = geoms.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(280)).await;
        let app_fb2 = app_fb.clone();
        let _ = app_fb.run_on_main_thread(move || {
            for (lbl, g) in &geoms_fb {
                if let Some(w) = app_fb2.get_webview_window(lbl) {
                    if !w.is_visible().unwrap_or(false) {
                        present_snip_window(&w, Some(*g));
                    }
                }
            }
        });
    });

    let selection = match tokio::time::timeout(Duration::from_secs(60), rx).await {
        Ok(Ok(r)) => r,
        _ => {
            let app_c = app.clone();
            let _ = app.run_on_main_thread(move || {
                destroy_all_snip_windows(&app_c);
            });
            None
        }
    };
    st.snip_data_urls.lock_safe().clear();
    st.snip_geoms.lock_safe().clear();

    let Some((mon_idx, [x0, y0, x1, y1])) = selection else {
        return Some(None);
    };
    let Some((_, g)) = geoms.get(mon_idx) else {
        return Some(None);
    };
    let Some((frame, _, _, _, _)) = frames.into_iter().nth(mon_idx) else {
        return Some(None);
    };
    let fw = frame.width();
    let fh = frame.height();
    let px0 = ((x0.clamp(0.0, 1.0) * fw as f64).round() as u32).min(fw.saturating_sub(1));
    let py0 = ((y0.clamp(0.0, 1.0) * fh as f64).round() as u32).min(fh.saturating_sub(1));
    let px1 = ((x1.clamp(0.0, 1.0) * fw as f64).round() as u32).min(fw);
    let py1 = ((y1.clamp(0.0, 1.0) * fh as f64).round() as u32).min(fh);
    if px1 <= px0 + 6 || py1 <= py0 + 6 {
        return Some(None);
    }
    let rx = g.x + (x0.clamp(0.0, 1.0) * g.w as f64).round() as i32;
    let ry = g.y + (y0.clamp(0.0, 1.0) * g.h as f64).round() as i32;
    let rw = ((x1.clamp(0.0, 1.0) - x0.clamp(0.0, 1.0)) * g.w as f64).round() as i32;
    let rh = ((y1.clamp(0.0, 1.0) - y0.clamp(0.0, 1.0)) * g.h as f64).round() as i32;
    let out = std::env::temp_dir().join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
    let out_c = out.clone();
    let ok = tokio::task::spawn_blocking(move || {
        let crop = image::imageops::crop_imm(&frame, px0, py0, px1 - px0, py1 - py0).to_image();
        crop.save(&out_c).is_ok()
    })
    .await
    .unwrap_or(false);
    if ok && out.exists() {
        Some(Some(CapturedArea {
            path: out,
            rect: Some([rx, ry, rw.max(16), rh.max(16)]),
            rect_is_logical: false,
        }))
    } else {
        Some(None)
    }
}

struct OcrCaptureGuard(AppHandle);
impl Drop for OcrCaptureGuard {
    fn drop(&mut self) {
        let app_clear = self.0.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            app_clear
                .state::<AppState>()
                .ocr_capturing
                .store(false, Ordering::SeqCst);
        });
    }
}

pub fn run_ocr_flow(app: AppHandle, silent: bool) {
    if app
        .state::<AppState>()
        .ocr_capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let _capture_guard = OcrCaptureGuard(app.clone());
        let (tx_hid, rx_hid) = tokio::sync::oneshot::channel::<bool>();
        let app_hide = app.clone();
        let _ = app.run_on_main_thread(move || {
            let st = app_hide.state::<AppState>();
            let mut hid_any = false;
            for lbl in ["mini", "pop", "hover", "overlay"] {
                if let Some(w) = app_hide.get_webview_window(lbl) {
                    if w.is_visible().unwrap_or(false) {
                        hid_any = true;
                        if lbl == "mini" {
                            hide_mini(&w, &st);
                        } else {
                            let _ = w.hide();
                        }
                    }
                }
            }
            let _ = tx_hid.send(hid_any);
        });
        if rx_hid.await.unwrap_or(false) {
            tokio::time::sleep(Duration::from_millis(160)).await;
        } else {
            #[cfg(target_os = "linux")]
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let path_opt = {
            #[cfg(target_os = "linux")]
            {
                let has_pw = !app.state::<AppState>().capturer.needs_wayland_auth();
                if has_pw {
                    match capture_via_pipewire_snip(&app).await {
                        Some(res) => res,
                        None => capture_interactive_area().await,
                    }
                } else {
                    capture_interactive_area().await
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                capture_interactive_area().await
            }
        };

        drop(_capture_guard);

        let Some(captured) = path_opt else {
            return;
        };
        let path = captured.path;
        let rect_opt = captured.rect.map(|[rx, ry, rw, rh]| {
            if captured.rect_is_logical && !cfg!(target_os = "macos") {
                // Tools like `slurp` on Wayland report logical compositor coordinates;
                // convert to physical pixels to match `show_overlay_rect` on Linux/Windows.
                let sf = crate::window::monitor_scale_at(&app, rx + rw / 2, ry + rh / 2);
                [
                    (rx as f64 * sf).round() as i32,
                    (ry as f64 * sf).round() as i32,
                    (rw as f64 * sf).round() as i32,
                    (rh as f64 * sf).round() as i32,
                ]
            } else {
                [rx, ry, rw, rh]
            }
        });
        let use_overlay = !silent
            && rect_opt.is_some()
            && app.state::<AppState>().config.lock_safe().ocr_overlay_replace;

        if use_overlay {
            let parsed = tokio::task::spawn_blocking({
                let p = path.clone();
                move || {
                    let ocr = ocr_image_blocks(&p);
                    let rgb = image::open(&p).ok().map(|i| i.to_rgb8());
                    (ocr, rgb)
                }
            })
            .await
            .unwrap_or_else(|_| (Err("OCR 线程异常".into()), None));

            let _ = std::fs::remove_file(&path);

            match parsed.0 {
                Ok((full_text, blocks, img_w, img_h)) if !blocks.is_empty() => {
                    crate::core::log::info(
                        "ocr",
                        &format!(
                            "interactive overlay blocks={} chars={}",
                            blocks.len(),
                            full_text.chars().count()
                        ),
                    );
                    if let Some([rx, ry, rw, rh]) = rect_opt {
                        run_ocr_blocks_overlay(
                            &app,
                            full_text,
                            blocks,
                            img_w,
                            img_h,
                            parsed.1,
                            rx,
                            ry,
                            rw,
                            rh,
                        )
                        .await;
                    } else {
                        query_in_mini(&app, &full_text);
                    }
                }
                Ok(_) => send_notification("HoverDict OCR", "未识别到文字"),
                Err(e) => {
                    crate::core::log::warn("ocr", &e);
                    send_notification("HoverDict OCR", &e);
                }
            }
            return;
        }

        let ocr_res = tokio::task::spawn_blocking({
            let p = path.clone();
            move || ocr_image_file(&p)
        })
        .await
        .unwrap_or_else(|_| Err("OCR 线程异常".into()));

        let _ = std::fs::remove_file(&path);

        match ocr_res {
            Ok(text) if !text.trim().is_empty() => {
                crate::core::log::info(
                    "ocr",
                    &format!("interactive ok chars={} silent={silent}", text.chars().count()),
                );
                if silent {
                    write_clipboard(&text);
                    let preview: String = text.chars().take(60).collect();
                    send_notification("HoverDict OCR", &format!("已复制识别文字\n{preview}"));
                } else {
                    query_in_mini(&app, &text);
                }
            }
            Ok(_) => send_notification("HoverDict OCR", "未识别到文字"),
            Err(e) => {
                crate::core::log::warn("ocr", &e);
                send_notification("HoverDict OCR", &e);
            }
        }
    });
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
        // Strip leading/trailing parenthetical notes like "（标牌用语）" or "（suggestion 的复数）"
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
    // For in-place overlays, extract only the first concise meaning rather than multi-line dict definitions.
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

/// Race up to 3 enabled matching services concurrently and return the FIRST valid translation
/// so in-place overlays feel as fast as (or faster than) the main translation window.
/// Prioritizes machine translators over dictionary services so single-word UI labels
/// render as concise translations instead of verbose dictionary entries.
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

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<String, String>>(candidates.len().max(1));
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
                // Immediately cancel losing racers so we don't trigger API 429 rate limits.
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

/// Decide `(from_lang, target_lang)` for an OCR overlay block given the whole screenshot's
/// language mix. Returns `None` if a pure-Chinese block on a predominantly-English page
/// should be left untouched instead of overwriting Chinese UI text with English.
fn resolve_overlay_block_langs(
    block_text: &str,
    page_is_mostly_english: bool,
) -> Option<(&'static str, String)> {
    let (cjk, latin) = count_cjk_and_latin(block_text);
    if page_is_mostly_english {
        if cjk > 0 && latin < 3 {
            // Pure Chinese label/heading on an English page: keep original Chinese untouched.
            return None;
        }
        if latin >= 3 {
            // Force explicit `en -> zh-CN` so mixed CJK+English blocks never fool Google/Youdao
            // auto-detect into treating the block as zh-CN and leaving English untranslated!
            return Some(("en", "zh-CN".into()));
        }
    }
    let detected = detect_language(block_text);
    let target = resolve_target_language(detected, "auto");
    Some((detected, target))
}

#[allow(clippy::too_many_arguments)]
async fn run_ocr_blocks_overlay(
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
    let seq = st.overlay_seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay_pinned.store(false, Ordering::SeqCst);

    let cfg = std::sync::Arc::new(st.config.lock_safe().clone());
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;

    let (total_cjk, total_latin) = count_cjk_and_latin(&full_original);
    // If the captured area has meaningful English text (at least 12 Latin letters and
    // Latin chars >= 1.5x CJK chars), treat it as an English-to-Chinese translation task.
    let page_is_mostly_english = total_latin >= 12 && total_latin * 2 >= total_cjk * 3;

    let mut raw_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut block_meta: Vec<(usize, String, String, bool, String, usize)> = Vec::new();
    let mut work_items: Vec<(usize, String, String, String, bool)> = Vec::new();

    for b in blocks.iter().take(80) {
        let cleaned = if cfg.auto_remove_line_breaks && b.text.contains('\n') {
            remove_pdf_line_breaks(&b.text)
        } else {
            b.text.trim().to_string()
        };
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

        // Expand each block slightly so original glyph edges never peek out
        let pad_x = (4.0 / iw).min(0.02);
        let pad_y = (2.5 / ih).min(0.015);
        let nx = ((b.x as f64 / iw) - pad_x).clamp(0.0, 0.985);
        let ny = ((b.y as f64 / ih) - pad_y).clamp(0.0, 0.985);
        let nw = ((b.w as f64 / iw) + pad_x * 2.0).clamp(0.02, 1.0 - nx);
        let nh = ((b.h as f64 / ih) + pad_y * 2.0).clamp(0.015, 1.0 - ny);
        let est_lines = b.text.lines().count().max(1);

        raw_rects.push((nx, ny, nw, nh));
        block_meta.push((idx, bg, fg, dark, cleaned.clone(), est_lines));
        work_items.push((idx, cleaned, from_lang.to_string(), target, dark));
    }

    // 2D collision clamping: prevent padded boxes from overlapping neighboring blocks' text
    for i in 0..raw_rects.len() {
        for j in (i + 1)..raw_rects.len() {
            let (ax, ay, aw, ah) = raw_rects[i];
            let (bx, by, bw, bh) = raw_rects[j];
            let ox = (ax + aw).min(bx + bw) - ax.max(bx);
            let oy = (ay + ah).min(by + bh) - ay.max(by);
            if ox > 0.001 && oy > 0.001 {
                if oy <= ox {
                    // Trim vertically at the midpoint between the two stacked blocks
                    if ay <= by {
                        let mid = (ay + ah + by) * 0.5;
                        raw_rects[i].3 = (mid - ay).max(0.012);
                        let new_by = mid.max(by);
                        raw_rects[j].3 = ((by + bh) - new_by).max(0.012);
                        raw_rects[j].1 = new_by;
                    } else {
                        let mid = (by + bh + ay) * 0.5;
                        raw_rects[j].3 = (mid - by).max(0.012);
                        let new_ay = mid.max(ay);
                        raw_rects[i].3 = ((ay + ah) - new_ay).max(0.012);
                        raw_rects[i].1 = new_ay;
                    }
                } else {
                    // Trim horizontally at the midpoint between side-by-side blocks
                    if ax <= bx {
                        let mid = (ax + aw + bx) * 0.5;
                        raw_rects[i].2 = (mid - ax).max(0.015);
                        let new_bx = mid.max(bx);
                        raw_rects[j].2 = ((bx + bw) - new_bx).max(0.015);
                        raw_rects[j].0 = new_bx;
                    } else {
                        let mid = (bx + bw + ax) * 0.5;
                        raw_rects[j].2 = (mid - bx).max(0.015);
                        let new_ax = mid.max(ax);
                        raw_rects[i].2 = ((ax + aw) - new_ax).max(0.015);
                        raw_rects[i].0 = new_ax;
                    }
                }
            }
        }
    }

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
    let _ = app.emit_to(
        "overlay",
        "overlay-state",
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

    // Group contiguous blocks sharing the same (from_lang, target) into batches (up to 10 blocks / 1100 chars)
    // to reduce HTTP requests by ~10x and prevent API 429 rate-limits from halting translation halfway.
    type BatchGroup = (String, String, Vec<(usize, String)>);
    let mut batches: Vec<BatchGroup> = Vec::new();
    for (idx, text, from_lang, target, _) in work_items {
        let single_line = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let need_new = match batches.last() {
            None => true,
            Some((last_from, last_tgt, items)) => {
                *last_from != from_lang
                    || *last_tgt != target
                    || items.len() >= 10
                    || items.iter().map(|(_, s)| s.chars().count() + 1).sum::<usize>()
                        + single_line.chars().count()
                        > 1100
            }
        };
        if need_new {
            batches.push((from_lang, target, vec![(idx, single_line)]));
        } else if let Some((_, _, items)) = batches.last_mut() {
            items.push((idx, single_line));
        }
    }

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(3));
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
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                let (idx, text) = items.into_iter().next().unwrap();
                let (translated, err) =
                    translate_fastest_race(eng, c, seq, text, from_lang, target).await;
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
                    return results;
                }
                let _ = app_c.emit_to(
                    "overlay",
                    "overlay-block-update",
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
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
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
            if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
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
                        let _ = app_c.emit_to(
                            "overlay",
                            "overlay-block-update",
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

            // Fallback: translate each block in this batch individually with gentle pacing.
            for (idx, text) in items {
                let _permit = sem_c.acquire().await.ok();
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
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
                if app_c.state::<AppState>().overlay_seq.load(Ordering::SeqCst) != seq {
                    break;
                }
                let _ = app_c.emit_to(
                    "overlay",
                    "overlay-block-update",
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
    if cfg.auto_copy_translation && st.overlay_seq.load(Ordering::SeqCst) == seq {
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
        let [ex, ey, ew, eh] = super::selection::estimate_selection_rect(cx, cy, &text);
        (ex, ey, ew, eh, sw, sh)
    } else {
        query_in_mini(app, &text);
        return;
    };

    let st = app.state::<AppState>();
    let seq = st.overlay_seq.fetch_add(1, Ordering::SeqCst) + 1;
    st.overlay_pinned.store(false, Ordering::SeqCst);
    let cfg = std::sync::Arc::new(st.config.lock_safe().clone());

    // Sample background color quickly (skip Wayland portal spin-up only if unauthorized)
    let fallback_colors = || {
        if resolve_dark(&cfg) {
            ("#1a1e28".to_string(), "#f1f5f9".to_string(), true)
        } else {
            ("#ffffff".to_string(), "#0f172a".to_string(), false)
        }
    };
    let (bg, fg, dark) = if !st.capturer.needs_wayland_auth() {
        if let Some((crop, _, _, _, _)) = st
            .capturer
            .capture_region(rx, ry, rw.min(280), rh.min(140), sw, sh)
            .await
        {
            sample_rgb_border_color(&crop)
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
    let _ = app.emit_to(
        "overlay",
        "overlay-state",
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
    if st.overlay_seq.load(Ordering::SeqCst) != seq {
        return;
    }
    if cfg.auto_copy_translation && err.is_none() && !translated.is_empty() {
        let cp = translated.clone();
        drop(tokio::task::spawn_blocking(move || write_clipboard(&cp)));
    }
    let _ = app.emit_to(
        "overlay",
        "overlay-block-update",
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
        // Mostly-English page: pure Chinese UI label is skipped; mixed CJK+English forces en -> zh-CN
        assert_eq!(resolve_overlay_block_langs("提示", true), None);
        assert_eq!(
            resolve_overlay_block_langs("步骤1: Click here to continue", true),
            Some(("en", "zh-CN".into()))
        );
        // Mostly-Chinese page: Chinese translates to English
        assert_eq!(
            resolve_overlay_block_langs("这是一段中文说明", false),
            Some(("zh-CN", "en".into()))
        );
    }
}

