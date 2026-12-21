//! Linux PipeWire multi-monitor interactive snip capture via `UiHost`.
//! Passes raw `RgbImage` frames directly to the native Slint snip window (zero JPEG/Base64 overhead).

use std::sync::Arc;
use std::time::Duration;

use crate::platform::cursor::probe_exact_cursor;
use crate::platform::ocr::CapturedArea;
use crate::state::SnipGeom;
use crate::ui_host::AppContext;

fn resolve_pw_monitor_phys(
    ctx: &Arc<AppContext>,
    mx: i32,
    my: i32,
    mw: i32,
    mh: i32,
    frame_w: u32,
    frame_h: u32,
) -> (i32, i32, i32, i32, f64) {
    let monitors = ctx.ui.available_monitors();
    if !monitors.is_empty() {
        let mut best: Option<(i64, i32, i32, i32, i32, f64)> = None;
        for m in &monitors {
            let sf = m.scale.max(0.5);
            let px = m.x;
            let py = m.y;
            let pw = m.w;
            let ph = m.h;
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
    (mx, my, mw.max(1), mh.max(1), 1.0)
}

pub(super) async fn capture_via_pipewire_snip(ctx: &Arc<AppContext>) -> Option<Option<CapturedArea>> {
    let (cx, cy, sw, sh) = tokio::task::spawn_blocking(probe_exact_cursor)
        .await
        .ok()
        .flatten()
        .unwrap_or((0, 0, 0, 0));
    let frames = ctx.state.capturer.grab_all_frames(sw, sh).await?;
    if frames.is_empty() {
        return None;
    }

    let mut geoms: Vec<SnipGeom> = frames
        .iter()
        .map(|(frame, mx, my, mw, mh)| {
            let (px, py, pw, ph, sf) =
                resolve_pw_monitor_phys(ctx, *mx, *my, *mw, *mh, frame.width(), frame.height());
            let has_cursor = cx >= px && cx < px + pw && cy >= py && cy < py + ph;
            SnipGeom {
                x: px,
                y: py,
                w: pw,
                h: ph,
                scale: sf,
                has_cursor,
            }
        })
        .collect();
    if !geoms.iter().any(|g| g.has_cursor) {
        if let Some(first) = geoms.first_mut() {
            first.has_cursor = true;
        }
    }

    let rgb_frames: Vec<image::RgbImage> = frames.iter().map(|(f, _, _, _, _)| f.clone()).collect();
    let (tx, rx) = tokio::sync::oneshot::channel();
    ctx.state.snip.set_tx(tx);

    let built = ctx.ui.open_snip_windows(rgb_frames, geoms.clone());
    if built == 0 {
        ctx.state.snip.take_tx();
        return None;
    }

    let selection = match tokio::time::timeout(Duration::from_secs(60), rx).await {
        Ok(Ok(r)) => r,
        _ => {
            ctx.ui.destroy_snip_windows();
            None
        }
    };

    let Some((mon_idx, [x0, y0, x1, y1])) = selection else {
        return Some(None);
    };
    let Some(g) = geoms.get(mon_idx) else {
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
