use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize};

use crate::state::AppState;

/// Normalized monitor bounds & work area in the platform's native window-positioning
/// coordinate space (logical points on macOS, physical pixels on Windows/Linux).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub work_x: i32,
    pub work_y: i32,
    pub work_w: i32,
    pub work_h: i32,
    pub scale: f64,
}

#[inline]
fn platform_coord_scale(scale: f64) -> f64 {
    #[cfg(target_os = "macos")]
    {
        let _ = scale;
        1.0
    }
    #[cfg(not(target_os = "macos"))]
    {
        scale.max(0.5)
    }
}

fn monitor_to_rect(m: &tauri::Monitor) -> MonitorRect {
    let p = m.position();
    let s = m.size();
    let wa = m.work_area();
    let sf = m.scale_factor().max(0.5);
    #[cfg(target_os = "macos")]
    {
        MonitorRect {
            x: (p.x as f64 / sf).round() as i32,
            y: (p.y as f64 / sf).round() as i32,
            w: (s.width as f64 / sf).round() as i32,
            h: (s.height as f64 / sf).round() as i32,
            work_x: (wa.position.x as f64 / sf).round() as i32,
            work_y: (wa.position.y as f64 / sf).round() as i32,
            work_w: (wa.size.width as f64 / sf).round() as i32,
            work_h: (wa.size.height as f64 / sf).round() as i32,
            scale: sf,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        MonitorRect {
            x: p.x,
            y: p.y,
            w: s.width as i32,
            h: s.height as i32,
            work_x: wa.position.x,
            work_y: wa.position.y,
            work_w: wa.size.width as i32,
            work_h: wa.size.height as i32,
            scale: sf,
        }
    }
}

/// Pick the monitor containing `(px, py)`, falling back to the nearest monitor center.
pub fn pick_monitor_rect(monitors: &[MonitorRect], px: i32, py: i32) -> Option<MonitorRect> {
    monitors
        .iter()
        .copied()
        .find(|m| px >= m.x && px < m.x + m.w && py >= m.y && py < m.y + m.h)
        .or_else(|| {
            monitors.iter().copied().min_by_key(|m| {
                let dx = (px - (m.x + m.w / 2)) as i64;
                let dy = (py - (m.y + m.h / 2)) as i64;
                dx * dx + dy * dy
            })
        })
}

/// Clamp a window rectangle of size `(pw, ph)` strictly inside `mon`'s work area with `margin`.
pub fn clamp_rect_to_work_area(
    mon: MonitorRect,
    x: i32,
    y: i32,
    pw: i32,
    ph: i32,
    margin: i32,
) -> (i32, i32) {
    let min_x = mon.work_x + margin;
    let max_x = (mon.work_x + mon.work_w - pw - margin).max(min_x);
    let min_y = mon.work_y + margin;
    let max_y = (mon.work_y + mon.work_h - ph - margin).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

pub fn monitor_rect_at(app: &AppHandle, px: i32, py: i32) -> Option<MonitorRect> {
    let monitors = app.available_monitors().ok()?;
    let rects: Vec<MonitorRect> = monitors.iter().map(monitor_to_rect).collect();
    pick_monitor_rect(&rects, px, py)
}

/// Compute the safe work area `(x, y, w, h, scale_factor)` of a monitor in the
/// platform's native window-positioning coordinate space (logical points on macOS,
/// physical pixels on Windows/Linux).
pub(super) fn monitor_work_area_coords(m: &tauri::Monitor) -> (i32, i32, i32, i32, f64) {
    let r = monitor_to_rect(m);
    (r.work_x, r.work_y, r.work_w, r.work_h, r.scale)
}

/// Return the DPI scale factor of the monitor containing `(px, py)` (in platform
/// positioning coordinates: logical points on macOS, physical pixels on Windows/Linux).
pub fn monitor_scale_at(app: &AppHandle, px: i32, py: i32) -> f64 {
    monitor_rect_at(app, px, py).map(|m| m.scale).unwrap_or(1.0)
}

/// Map a physical screen rectangle `(px, py, pw, ph)` into GDK global logical coordinates
/// accurately even on mixed-DPI multi-monitor Linux setups (where `px / sf` is wrong).
#[cfg(target_os = "linux")]
pub fn phys_to_gdk_logical(
    app: &AppHandle,
    px: i32,
    py: i32,
    pw: i32,
    ph: i32,
) -> (i32, i32, i32, i32) {
    use gdk::prelude::MonitorExt;

    let cx = px + pw / 2;
    let cy = py + ph / 2;
    let mon_info = app.available_monitors().ok().and_then(|monitors| {
        monitors
            .iter()
            .find(|m| {
                let p = m.position();
                let s = m.size();
                cx >= p.x && cx < p.x + s.width as i32 && cy >= p.y && cy < p.y + s.height as i32
            })
            .or_else(|| {
                monitors.iter().min_by_key(|m| {
                    let p = m.position();
                    let s = m.size();
                    let dx = (cx - (p.x + s.width as i32 / 2)) as i64;
                    let dy = (cy - (p.y + s.height as i32 / 2)) as i64;
                    dx * dx + dy * dy
                })
            })
            .map(|m| (*m.position(), *m.size(), m.scale_factor().max(0.5)))
    });

    if let Some((mp, ms, sf)) = mon_info {
        let lw = ((pw as f64 / sf).round() as i32).max(1);
        let lh = ((ph as f64 / sf).round() as i32).max(1);
        if let Some(display) = gdk::Display::default() {
            let n = display.n_monitors();
            let target_lw = (ms.width as f64 / sf).round() as i32;
            let target_lh = (ms.height as f64 / sf).round() as i32;
            let mut best_geo: Option<(i64, i32, i32)> = None;
            for i in 0..n {
                if let Some(gm) = display.monitor(i) {
                    let geo = gm.geometry();
                    let gsf = gm.scale_factor().max(1) as f64;
                    let d_size = (geo.width() - target_lw).abs() as i64
                        + (geo.height() - target_lh).abs() as i64;
                    let d_scale = ((gsf - sf).abs() * 100.0).round() as i64;
                    let d_pos = (geo.x() - (mp.x as f64 / sf).round() as i32).abs() as i64
                        + (geo.y() - (mp.y as f64 / sf).round() as i32).abs() as i64;
                    let score = d_size * 8 + d_scale * 4 + d_pos;
                    if best_geo.map(|b| score < b.0).unwrap_or(true) {
                        best_geo = Some((score, geo.x(), geo.y()));
                    }
                }
            }
            if let Some((_, gx, gy)) = best_geo {
                let lx = gx + ((px - mp.x) as f64 / sf).round() as i32;
                let ly = gy + ((py - mp.y) as f64 / sf).round() as i32;
                return (lx, ly, lw, lh);
            }
        }
        let lx = (px as f64 / sf).round() as i32;
        let ly = (py as f64 / sf).round() as i32;
        return (lx, ly, lw, lh);
    }

    (px, py, pw.max(1), ph.max(1))
}

pub fn clamp_pos_for_app(
    app: &AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    sw: i32,
    sh: i32,
) -> (i32, i32) {
    if let Some(mon) = monitor_rect_at(app, x, y) {
        let cs = platform_coord_scale(mon.scale);
        let pw = (w as f64 * cs).round() as i32;
        let ph = (h as f64 * cs).round() as i32;
        let margin = (8.0 * cs).round() as i32;
        return clamp_rect_to_work_area(mon, x, y, pw, ph, margin);
    }
    clamp_pos(x, y, w, h, sw, sh)
}

pub fn clamp_pos(x: i32, y: i32, w: i32, h: i32, sw: i32, sh: i32) -> (i32, i32) {
    let nx = x.clamp(8, (sw - w - 8).max(8));
    let ny = y.clamp(8, (sh - h - 8).max(8));
    (nx, ny)
}

pub fn apply_geometry(win: &tauri::WebviewWindow, geom: [i32; 4]) {
    let [mut x, mut y, w, h] = geom;
    let cw = w.clamp(240, 2560) as u32;
    let ch = h.clamp(160, 2000) as u32;
    if let Ok(monitors) = win.app_handle().available_monitors() {
        if !monitors.is_empty() {
            let visible_on_any = monitors.iter().any(|m| {
                let p = m.position();
                let s = m.size();
                let ix0 = x.max(p.x);
                let iy0 = y.max(p.y);
                let ix1 = (x + cw as i32).min(p.x + s.width as i32);
                let iy1 = (y + ch as i32).min(p.y + s.height as i32);
                (ix1 - ix0) >= 80 && (iy1 - iy0) >= 40
            });
            if !visible_on_any {
                if let Some(m) = win
                    .app_handle()
                    .primary_monitor()
                    .ok()
                    .flatten()
                    .or_else(|| monitors.into_iter().next())
                {
                    let wa = m.work_area();
                    let min_x = wa.position.x + 8;
                    let max_x = (wa.position.x + wa.size.width as i32 - cw as i32 - 8).max(min_x);
                    let min_y = wa.position.y + 8;
                    let max_y = (wa.position.y + wa.size.height as i32 - ch as i32 - 8).max(min_y);
                    x = x.clamp(min_x, max_x);
                    y = y.clamp(min_y, max_y);
                }
            }
        }
    }
    let _ = win.set_position(PhysicalPosition::new(x, y));
    let _ = win.set_size(PhysicalSize::new(cw, ch));
}

pub fn save_window_geom(
    app: &AppHandle,
    win: &tauri::WebviewWindow,
    state: &AppState,
    key: &str,
    immediate: bool,
) {
    if !win.is_visible().unwrap_or(false) {
        return;
    }
    if let (Ok(pos), Ok(size)) = (win.outer_position(), win.inner_size()) {
        if size.width >= 240 && size.height >= 160 && size.width <= 3840 && size.height <= 2400 {
            let geom = [pos.x, pos.y, size.width as i32, size.height as i32];
            let changed = if let Ok(mut cfg) = state.config.try_lock() {
                if cfg.window_geometry.get(key) != Some(&geom) {
                    let mut next = (**cfg).clone();
                    next.window_geometry.insert(key.to_string(), geom);
                    *cfg = std::sync::Arc::new(next);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                let gen = state.mini.geom_save_gen.fetch_add(1, Ordering::SeqCst) + 1;
                if immediate {
                    let live_tok = state.capturer.restore_token();
                    let cfg_snap = if !live_tok.is_empty() {
                        state.update_config(|c| c.screencast_restore_token = live_tok)
                    } else {
                        state.config_snapshot()
                    };
                    tauri::async_runtime::spawn_blocking(move || {
                        let _ = cfg_snap.save();
                    });
                } else {
                    let app_c = app.clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let st = app_c.state::<AppState>();
                        if st.mini.geom_save_gen.load(Ordering::SeqCst) == gen {
                            let live_tok = st.capturer.restore_token();
                            let cfg_snap = if !live_tok.is_empty() {
                                st.update_config(|c| c.screencast_restore_token = live_tok)
                            } else {
                                st.config_snapshot()
                            };
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = cfg_snap.save();
                            })
                            .await;
                        }
                    });
                }
            }
        }
    }
}

/// Place a popup/window of logical size `(w, h)` near cursor `(cx, cy)` without occluding
/// the text directly under the cursor: prefers below, then above, then right/left, clamped
/// strictly inside the active monitor bounds.
pub fn place_avoiding_cursor(
    app: &AppHandle,
    cx: i32,
    cy: i32,
    w: i32,
    h: i32,
    sw: i32,
    sh: i32,
) -> (i32, i32) {
    let (mx, my, mw, mh, pw, ph, pad, margin) = if let Some(mon) = monitor_rect_at(app, cx, cy) {
        let cs = platform_coord_scale(mon.scale);
        (
            mon.work_x,
            mon.work_y,
            mon.work_w,
            mon.work_h,
            (w as f64 * cs).round() as i32,
            (h as f64 * cs).round() as i32,
            (24.0 * cs).round() as i32,
            (8.0 * cs).round() as i32,
        )
    } else {
        (0, 0, sw.max(800), sh.max(600), w, h, 24, 8)
    };

    let min_x = mx + margin;
    let max_x = (mx + mw - pw - margin).max(min_x);
    let min_y = my + margin;
    let max_y = (my + mh - ph - margin).max(min_y);

    if cy + pad + ph <= my + mh - margin {
        let px = (cx - pw / 5).clamp(min_x, max_x);
        return (px, cy + pad);
    }
    if cy - pad - ph >= my + margin {
        let px = (cx - pw / 5).clamp(min_x, max_x);
        return (px, cy - pad - ph);
    }
    if cx + pad + pw <= mx + mw - margin {
        return (cx + pad, (cy - ph / 3).clamp(min_y, max_y));
    }
    if cx - pad - pw >= mx + margin {
        return (cx - pad - pw, (cy - ph / 3).clamp(min_y, max_y));
    }
    ((cx + pad).clamp(min_x, max_x), (cy + pad).clamp(min_y, max_y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_geometry_handles_negative_and_mixed_dpi_monitors() {
        let left = MonitorRect {
            x: -1920,
            y: 0,
            w: 1920,
            h: 1080,
            work_x: -1920,
            work_y: 0,
            work_w: 1920,
            work_h: 1040,
            scale: 1.0,
        };
        let primary = MonitorRect {
            x: 0,
            y: 0,
            w: 3840,
            h: 2160,
            work_x: 0,
            work_y: 0,
            work_w: 3840,
            work_h: 2080,
            scale: 2.0,
        };
        let mons = [left, primary];

        assert_eq!(pick_monitor_rect(&mons, -500, 300), Some(left));
        assert_eq!(pick_monitor_rect(&mons, 1200, 900), Some(primary));
        assert_eq!(pick_monitor_rect(&mons, -2100, 500), Some(left));

        let (cx, cy) = clamp_rect_to_work_area(left, -1950, 1020, 300, 120, 8);
        assert_eq!(cx, -1912);
        assert_eq!(cy, 1040 - 120 - 8);
    }
}
