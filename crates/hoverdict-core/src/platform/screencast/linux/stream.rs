//! GStreamer PipeWire frame extraction and multi-monitor frame grabbing.

use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use image::RgbImage;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::core::sync::LockExt;
use crate::platform::{desktop_env, is_wayland};

use super::SilentCapturer;

/// Maximum age for reusing a cached PipeWire frame when the compositor hasn't pushed
/// a new damage frame (static screen). Beyond this, avoid returning very stale frames
/// across long idle intervals.
const MAX_CACHED_FRAME_AGE: Duration = Duration::from_secs(12);

fn sample_to_rgb(sample: &gst::Sample) -> Option<RgbImage> {
    let caps = sample.caps()?;
    let info = gst_video::VideoInfo::from_caps(caps).ok()?;
    let buf = sample.buffer()?;
    let map = buf.map_readable().ok()?;
    let w = info.width() as usize;
    let h = info.height() as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let stride = info.stride()[0] as usize;
    let data = map.as_slice();
    let mut rgb = Vec::with_capacity(w * h * 3);
    match info.format() {
        gst_video::VideoFormat::Rgb => {
            let row_bytes = w * 3;
            for y in 0..h {
                let start = y * stride;
                if start + row_bytes <= data.len() {
                    rgb.extend_from_slice(&data[start..start + row_bytes]);
                }
            }
        }
        gst_video::VideoFormat::Bgr => {
            let row_bytes = w * 3;
            for y in 0..h {
                let start = y * stride;
                if start + row_bytes <= data.len() {
                    for px in data[start..start + row_bytes].as_chunks::<3>().0 {
                        rgb.push(px[2]);
                        rgb.push(px[1]);
                        rgb.push(px[0]);
                    }
                }
            }
        }
        gst_video::VideoFormat::Bgrx | gst_video::VideoFormat::Bgra => {
            let row_bytes = w * 4;
            for y in 0..h {
                let start = y * stride;
                if start + row_bytes <= data.len() {
                    for px in data[start..start + row_bytes].as_chunks::<4>().0 {
                        rgb.push(px[2]);
                        rgb.push(px[1]);
                        rgb.push(px[0]);
                    }
                }
            }
        }
        gst_video::VideoFormat::Rgbx | gst_video::VideoFormat::Rgba => {
            let row_bytes = w * 4;
            for y in 0..h {
                let start = y * stride;
                if start + row_bytes <= data.len() {
                    for px in data[start..start + row_bytes].as_chunks::<4>().0 {
                        rgb.push(px[0]);
                        rgb.push(px[1]);
                        rgb.push(px[2]);
                    }
                }
            }
        }
        _ => return None,
    }
    RgbImage::from_raw(w as u32, h as u32, rgb)
}

impl SilentCapturer {
    pub(super) async fn grab_stream_for_point(
        &self,
        cx: i32,
        cy: i32,
        screen_w: i32,
        screen_h: i32,
    ) -> Option<(Arc<RgbImage>, i32, i32, i32, i32)> {
        let state = self.state.clone();
        let res = tokio::task::spawn_blocking(move || {
            let (idx, appsink, has_cached, mx, my, mw, mh) = {
                let mut g = state.lock_safe();
                if g.streams.is_empty() {
                    return None;
                }
                g.last_used = Instant::now();
                let geoms: Vec<(i32, i32, i32, i32)> = g
                    .streams
                    .iter()
                    .map(|s| (s.mon_x, s.mon_y, s.mon_w, s.mon_h))
                    .collect();
                let exact_idx = select_stream_index(&geoms, cx, cy);
                let picked_idx = if let Some(idx) = exact_idx {
                    g.missing_monitor_auth = false;
                    idx
                } else {
                    let any_has_geom = g.streams.iter().any(|s| s.mon_w > 0 && s.mon_h > 0);
                    if any_has_geom {
                        // Cursor is on a monitor that wasn't selected in the ScreenCast portal
                        // (e.g. user authorized only the primary screen or plugged in a 2nd monitor).
                        // Do NOT silently crop the wrong monitor — signal re-authorization instead.
                        g.missing_monitor_auth = true;
                        crate::core::log::warn(
                            "screencast",
                            &format!(
                                "point ({cx},{cy}) outside all {} authorized PipeWire stream(s)",
                                g.streams.len()
                            ),
                        );
                        return None;
                    }
                    g.missing_monitor_auth = false;
                    0
                };
                let s = &mut g.streams[picked_idx];
                let eff_w = if s.mon_w > 0 { s.mon_w } else { screen_w };
                let eff_h = if s.mon_h > 0 { s.mon_h } else { screen_h };
                let has_cached = match &s.last_frame {
                    Some((_, at)) if at.elapsed() <= MAX_CACHED_FRAME_AGE => true,
                    Some(_) => {
                        s.last_frame = None;
                        false
                    }
                    None => false,
                };
                (
                    picked_idx,
                    s.appsink.clone(),
                    has_cached,
                    s.mon_x,
                    s.mon_y,
                    eff_w,
                    eff_h,
                )
            };

            let initial_wait = if has_cached {
                gst::ClockTime::from_mseconds(40)
            } else {
                gst::ClockTime::from_mseconds(1200)
            };
            let mut latest = appsink.try_pull_sample(initial_wait);
            for _ in 0..3 {
                match appsink.try_pull_sample(gst::ClockTime::from_mseconds(5)) {
                    Some(newer) => latest = Some(newer),
                    None => break,
                }
            }

            if let Some(sample) = latest {
                if let Some(img) = sample_to_rgb(&sample) {
                    let shared = Arc::new(img);
                    let mut g = state.lock_safe();
                    g.last_used = Instant::now();
                    if let Some(s) = g.streams.get_mut(idx) {
                        s.last_frame = Some((Arc::clone(&shared), Instant::now()));
                    }
                    let out_w = if mw > 0 { mw } else { shared.width() as i32 };
                    let out_h = if mh > 0 { mh } else { shared.height() as i32 };
                    return Some((shared, mx, my, out_w, out_h));
                }
            }
            let mut g = state.lock_safe();
            let (shared, captured_at) = g.streams.get(idx).and_then(|s| s.last_frame.clone())?;
            if captured_at.elapsed() > MAX_CACHED_FRAME_AGE {
                if let Some(s) = g.streams.get_mut(idx) {
                    s.last_frame = None;
                }
                crate::core::log::warn(
                    "screencast",
                    "discarding stale cached PipeWire frame exceeding max age",
                );
                return None;
            }
            let out_w = if mw > 0 { mw } else { shared.width() as i32 };
            let out_h = if mh > 0 { mh } else { shared.height() as i32 };
            Some((shared, mx, my, out_w, out_h))
        })
        .await
        .ok()
        .flatten();

        // Hover OCR: keep the PipeWire stream warm for 2s so rapid consecutive word hovers
        // stay instant (~40ms), then automatically tear it down once idle.
        if !self.restore_token().is_empty() {
            self.schedule_idle_stop_after(std::time::Duration::from_secs(2));
        } else {
            self.schedule_idle_stop();
        }
        res
    }


    pub async fn grab_all_frames(
        &self,
        screen_w: i32,
        screen_h: i32,
    ) -> Option<Vec<(Arc<RgbImage>, i32, i32, i32, i32)>> {
        if !is_wayland() || matches!(desktop_env().as_str(), "sway" | "hyprland") {
            return None;
        }
        self.ensure_session_started().await?;
        let state = self.state.clone();
        let res = tokio::task::spawn_blocking(move || {
            type FrameTarget = (usize, gst_app::AppSink, bool, i32, i32, i32, i32);
            let targets: Vec<FrameTarget> = {
                let mut g = state.lock_safe();
                if g.streams.is_empty() {
                    return None;
                }
                g.last_used = Instant::now();
                g.streams
                    .iter_mut()
                    .enumerate()
                    .map(|(idx, s)| {
                        let eff_w = if s.mon_w > 0 { s.mon_w } else { screen_w };
                        let eff_h = if s.mon_h > 0 { s.mon_h } else { screen_h };
                        let has_cached = match &s.last_frame {
                            Some((_, at)) if at.elapsed() <= MAX_CACHED_FRAME_AGE => true,
                            Some(_) => {
                                s.last_frame = None;
                                false
                            }
                            None => false,
                        };
                        (
                            idx,
                            s.appsink.clone(),
                            has_cached,
                            s.mon_x,
                            s.mon_y,
                            eff_w,
                            eff_h,
                        )
                    })
                    .collect()
            };

            type CapturedFrame = (Arc<RgbImage>, i32, i32, i32, i32);
            let mut results: Vec<Option<CapturedFrame>> =
                vec![None; targets.len()];
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(targets.len());
                for (slot, (idx, appsink, has_cached, mx, my, mw, mh)) in
                    targets.into_iter().enumerate()
                {
                    let state_c = state.clone();
                    handles.push((
                        slot,
                        s.spawn(move || {
                            let initial_wait = if has_cached {
                                gst::ClockTime::from_mseconds(60)
                            } else {
                                gst::ClockTime::from_mseconds(2200)
                            };
                            let mut latest = appsink.try_pull_sample(initial_wait);
                            for _ in 0..3 {
                                match appsink.try_pull_sample(gst::ClockTime::from_mseconds(5)) {
                                    Some(newer) => latest = Some(newer),
                                    None => break,
                                }
                            }
                            let img_opt = if let Some(sample) = latest {
                                if let Some(img) = sample_to_rgb(&sample) {
                                    let shared = Arc::new(img);
                                    let mut g = state_c.lock_safe();
                                    g.last_used = Instant::now();
                                    if let Some(st) = g.streams.get_mut(idx) {
                                        st.last_frame =
                                            Some((Arc::clone(&shared), Instant::now()));
                                    }
                                    Some(shared)
                                } else {
                                    let g = state_c.lock_safe();
                                    g.streams
                                        .get(idx)
                                        .and_then(|st| st.last_frame.clone())
                                        .filter(|(_, at)| at.elapsed() <= MAX_CACHED_FRAME_AGE)
                                        .map(|(f, _)| f)
                                }
                            } else {
                                let g = state_c.lock_safe();
                                g.streams
                                    .get(idx)
                                    .and_then(|st| st.last_frame.clone())
                                    .filter(|(_, at)| at.elapsed() <= MAX_CACHED_FRAME_AGE)
                                    .map(|(f, _)| f)
                            };
                            img_opt.map(|img| {
                                let out_w = if mw > 0 { mw } else { img.width() as i32 };
                                let out_h = if mh > 0 { mh } else { img.height() as i32 };
                                (img, mx, my, out_w, out_h)
                            })
                        }),
                    ));
                }
                for (slot, h) in handles {
                    if let Ok(item) = h.join() {
                        results[slot] = item;
                    }
                }
            });
            let out: Vec<_> = results.into_iter().flatten().collect();
            if out.is_empty() {
                None
            } else {
                Some(out)
            }
        })
        .await
        .ok()
        .flatten();

        if !self.restore_token().is_empty() {
            self.schedule_idle_stop_after(std::time::Duration::from_secs(2));
        } else {
            self.schedule_idle_stop();
        }
        res
    }
}

fn select_stream_index(geoms: &[(i32, i32, i32, i32)], px: i32, py: i32) -> Option<usize> {
    geoms.iter().position(|&(mx, my, mw, mh)| {
        mw > 0 && mh > 0 && px >= mx && px < mx + mw && py >= my && py < my + mh
    })
}

#[cfg(test)]
mod tests {
    use super::select_stream_index;

    #[test]
    fn select_stream_index_uses_cursor_anchor_near_bottom_edge_and_stacked_monitors() {
        let single = [(0, 0, 1920, 1080)];
        // Cursor near bottom edge y=1074 stays inside [0, 1080) even though crop center y+15=1089 would miss.
        assert_eq!(select_stream_index(&single, 500, 1074), Some(0));
        assert_eq!(select_stream_index(&single, 500, 1089), None);

        // Vertically stacked monitors: anchor at y=1074 selects upper monitor (0), not lower (1).
        let stacked = [(0, 0, 1920, 1080), (0, 1080, 1920, 1080)];
        assert_eq!(select_stream_index(&stacked, 500, 1074), Some(0));
        assert_eq!(select_stream_index(&stacked, 500, 1080), Some(1));

        // Negative left-side monitor.
        let neg = [(-1920, 0, 1920, 1080), (0, 0, 1920, 1080)];
        assert_eq!(select_stream_index(&neg, -10, 500), Some(0));
    }
}
