//! Linux PipeWire multi-monitor interactive snip capture via `UiHost`.
//! Passes raw `RgbImage` frames directly to the native Slint snip window (zero JPEG/Base64 overhead).

use std::sync::Arc;
use std::time::Duration;

use crate::geometry::MonitorRect;
use crate::platform::cursor::probe_exact_cursor;
use crate::platform::ocr::{CapturedArea, CapturedFileOwnership};
use crate::platform::send_notification;
use crate::state::SnipGeom;
use crate::ui_host::AppContext;

fn monitor_stream_score(
    m: &MonitorRect,
    mx: i32,
    my: i32,
    mw: i32,
    mh: i32,
    frame_w: u32,
    frame_h: u32,
) -> i64 {
    let sf = m.scale.max(0.5);
    let d_phys = (m.x - mx).abs() as i64
        + (m.y - my).abs() as i64
        + (m.w - mw).abs() as i64
        + (m.h - mh).abs() as i64;
    let lx = (m.x as f64 / sf).round() as i32;
    let ly = (m.y as f64 / sf).round() as i32;
    let lw = (m.w as f64 / sf).round() as i32;
    let lh = (m.h as f64 / sf).round() as i32;
    let d_log = (lx - mx).abs() as i64
        + (ly - my).abs() as i64
        + (lw - mw).abs() as i64
        + (lh - mh).abs() as i64;
    let d_frame = (m.w - frame_w as i32).abs() as i64 + (m.h - frame_h as i32).abs() as i64;
    d_phys.min(d_log) * 4 + d_frame
}

/// Assign each PipeWire stream to a unique physical monitor (1-to-1 greedy best-score match)
/// so two monitors never collide onto the same display rect.
fn assign_pw_monitors_phys(
    monitors: &[MonitorRect],
    streams: &[(i32, i32, i32, i32, u32, u32)],
) -> Vec<(i32, i32, i32, i32)> {
    let mut out: Vec<Option<(i32, i32, i32, i32)>> = vec![None; streams.len()];
    if !monitors.is_empty() {
        let mut pairs: Vec<(i64, usize, usize)> = Vec::with_capacity(streams.len() * monitors.len());
        for (si, &(mx, my, mw, mh, fw, fh)) in streams.iter().enumerate() {
            for (mi, m) in monitors.iter().enumerate() {
                pairs.push((monitor_stream_score(m, mx, my, mw, mh, fw, fh), si, mi));
            }
        }
        pairs.sort_by_key(|&(score, _, _)| score);
        let mut used_s = vec![false; streams.len()];
        let mut used_m = vec![false; monitors.len()];
        for (_, si, mi) in pairs {
            if !used_s[si] && !used_m[mi] {
                used_s[si] = true;
                used_m[mi] = true;
                let m = &monitors[mi];
                out[si] = Some((m.x, m.y, m.w, m.h));
            }
        }
    }
    out.into_iter()
        .enumerate()
        .map(|(si, matched)| {
            matched.unwrap_or_else(|| {
                let (mx, my, mw, mh, fw, fh) = streams[si];
                (mx, my, mw.max(fw as i32).max(1), mh.max(fh as i32).max(1))
            })
        })
        .collect()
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

    let monitors = ctx.ui.available_monitors();
    let stream_specs: Vec<(i32, i32, i32, i32, u32, u32)> = frames
        .iter()
        .map(|(frame, mx, my, mw, mh)| (*mx, *my, *mw, *mh, frame.width(), frame.height()))
        .collect();
    let resolved = assign_pw_monitors_phys(&monitors, &stream_specs);

    let mut geoms: Vec<SnipGeom> = resolved
        .into_iter()
        .map(|(px, py, pw, ph)| {
            let has_cursor = cx >= px && cx < px + pw && cy >= py && cy < py + ph;
            SnipGeom {
                x: px,
                y: py,
                w: pw,
                h: ph,
                has_cursor,
            }
        })
        .collect();
    if !geoms.iter().any(|g| g.has_cursor) {
        if monitors.len() > geoms.len() {
            // Cursor is on a monitor that was NOT authorized in the ScreenCast portal
            // (e.g. user authorized only the primary monitor before connecting a 2nd screen).
            send_notification(
                "HoverDict 截屏提示",
                "当前屏幕未授权静默截屏：请在「设置 → 取词设置」点击「重新授权多屏静默截屏」并同时勾选所有显示器",
            );
            return Some(None);
        }
        if let Some(first) = geoms.first_mut() {
            first.has_cursor = true;
        }
    }

    let rgb_frames: Vec<Arc<image::RgbImage>> =
        frames.iter().map(|(f, _, _, _, _)| Arc::clone(f)).collect();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let session_id = ctx.state.snip.begin_session(tx);

    let built = ctx.ui.open_snip_windows(session_id, rgb_frames, geoms.clone());
    if built == 0 {
        ctx.state.snip.cancel_session(session_id);
        return None;
    }

    let outcome = match tokio::time::timeout(Duration::from_secs(60), rx).await {
        Ok(Ok(r)) => r,
        _ => {
            ctx.state.snip.cancel_session(session_id);
            ctx.ui.destroy_snip_windows();
            crate::state::SnipOutcome::Cancelled
        }
    };

    let (mon_idx, [x0, y0, x1, y1]) = match outcome {
        crate::state::SnipOutcome::Selected(idx, r) => (idx, r),
        crate::state::SnipOutcome::Cancelled => return Some(None),
        crate::state::SnipOutcome::OpenFailed => return None,
    };
    let Some(g) = geoms.get(mon_idx) else {
        return Some(None);
    };
    let Some((frame, _, _, _, _)) = frames.into_iter().nth(mon_idx) else {
        return Some(None);
    };
    let fw = frame.width();
    let fh = frame.height();
    let px0 = ((x0.clamp(0.0, 1.0) * fw as f64).floor() as u32).min(fw.saturating_sub(1));
    let py0 = ((y0.clamp(0.0, 1.0) * fh as f64).floor() as u32).min(fh.saturating_sub(1));
    let px1 = ((x1.clamp(0.0, 1.0) * fw as f64).ceil() as u32).min(fw);
    let py1 = ((y1.clamp(0.0, 1.0) * fh as f64).ceil() as u32).min(fh);
    if px1 <= px0 + 8 || py1 <= py0 + 8 {
        return Some(None);
    }
    // Map the actual cropped half-open pixel endpoints [px0, px1) x [py0, py1) back to desktop
    // coordinates so overlay placement matches the cropped image to the exact pixel.
    let rx0 = g.x + ((px0 as f64 / fw.max(1) as f64) * g.w as f64).round() as i32;
    let ry0 = g.y + ((py0 as f64 / fh.max(1) as f64) * g.h as f64).round() as i32;
    let rx1 = g.x + ((px1 as f64 / fw.max(1) as f64) * g.w as f64).round() as i32;
    let ry1 = g.y + ((py1 as f64 / fh.max(1) as f64) * g.h as f64).round() as i32;
    let rx = rx0;
    let ry = ry0;
    let rw = rx1 - rx0;
    let rh = ry1 - ry0;
    if rw < 8 || rh < 8 {
        return Some(None);
    }
    let crop = tokio::task::spawn_blocking(move || {
        image::imageops::crop_imm(&*frame, px0, py0, px1 - px0, py1 - py0).to_image()
    })
    .await
    .ok();
    if let Some(rgb) = crop {
        Some(Some(CapturedArea {
            path: None,
            file_ownership: CapturedFileOwnership::External,
            rgb: Some(rgb),
            rect: Some([rx, ry, rw, rh]),
            rect_is_logical: false,
        }))
    } else {
        Some(None)
    }
}
