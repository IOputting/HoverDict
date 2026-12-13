use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Manager};

use crate::core::sync::LockExt;
use crate::core::text::encode_base64;
use crate::platform::cursor::probe_exact_cursor;
use crate::platform::ocr::CapturedArea;
use crate::state::AppState;

pub(super) fn destroy_all_snip_windows(app: &AppHandle) {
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
                let d_frame =
                    (pw - frame_w as i32).abs() as i64 + (ph - frame_h as i32).abs() as i64;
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

pub(super) async fn capture_via_pipewire_snip(app: &AppHandle) -> Option<Option<CapturedArea>> {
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
