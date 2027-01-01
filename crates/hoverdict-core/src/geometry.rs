//! Multi-monitor & HiDPI coordinate math (GUI-framework-agnostic).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::state::AppState;
use crate::ui_host::UiHost;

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
    pub is_primary: bool,
}

#[inline]
pub fn platform_coord_scale(scale: f64) -> f64 {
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

pub fn monitor_rect_at(ui: &dyn UiHost, px: i32, py: i32) -> Option<MonitorRect> {
    let monitors = ui.available_monitors();
    pick_monitor_rect(&monitors, px, py)
}

pub fn monitor_scale_at(ui: &dyn UiHost, px: i32, py: i32) -> f64 {
    monitor_rect_at(ui, px, py).map(|m| m.scale).unwrap_or(1.0)
}

pub fn clamp_pos_for_host(
    ui: &dyn UiHost,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    sw: i32,
    sh: i32,
) -> (i32, i32) {
    if let Some(mon) = monitor_rect_at(ui, x, y) {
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

/// Clamp a saved `[x, y, w, h]` geometry into visible monitor space.
pub fn resolve_saved_geometry(monitors: &[MonitorRect], geom: [i32; 4]) -> (i32, i32, u32, u32) {
    let [mut x, mut y, w, h] = geom;
    let cw = w.clamp(240, 2560) as u32;
    let ch = h.clamp(160, 2000) as u32;
    if !monitors.is_empty() {
        let visible_on_any = monitors.iter().any(|m| {
            let ix0 = x.max(m.x);
            let iy0 = y.max(m.y);
            let ix1 = (x + cw as i32).min(m.x + m.w);
            let iy1 = (y + ch as i32).min(m.y + m.h);
            (ix1 - ix0) >= 80 && (iy1 - iy0) >= 40
        });
        if !visible_on_any {
            if let Some(m) = monitors
                .iter()
                .find(|m| m.is_primary)
                .or_else(|| monitors.first())
            {
                let min_x = m.work_x + 8;
                let max_x = (m.work_x + m.work_w - cw as i32 - 8).max(min_x);
                let min_y = m.work_y + 8;
                let max_y = (m.work_y + m.work_h - ch as i32 - 8).max(min_y);
                x = x.clamp(min_x, max_x);
                y = y.clamp(min_y, max_y);
            }
        }
    }
    (x, y, cw, ch)
}

pub fn persist_window_geom(state: Arc<AppState>, key: &str, geom: [i32; 4], immediate: bool) {
    if geom[2] < 240 || geom[3] < 160 || geom[2] > 3840 || geom[3] > 2400 {
        return;
    }
    let changed = state.try_update_window_geom(key, geom);
    if !changed {
        return;
    }
    let now = std::time::Instant::now();
    let target = if immediate {
        now
    } else {
        now + Duration::from_millis(300)
    };
    {
        let mut deadline = state
            .mini
            .geom_save_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *deadline = Some(target);
    }
    if state
        .mini
        .geom_save_scheduled
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    crate::runtime::spawn(async move {
        loop {
            let sleep_dur = {
                let mut deadline = state
                    .mini
                    .geom_save_deadline
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match *deadline {
                    Some(t) => {
                        let now = std::time::Instant::now();
                        if t > now {
                            Some(t - now)
                        } else {
                            *deadline = None;
                            None
                        }
                    }
                    None => {
                        state.mini.geom_save_scheduled.store(false, Ordering::SeqCst);
                        return;
                    }
                }
            };
            if let Some(dur) = sleep_dur {
                tokio::time::sleep(dur).await;
                continue;
            }
            let _ = state.persist_current_config_serialized().await;
            let more_pending = {
                let deadline = state
                    .mini
                    .geom_save_deadline
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if deadline.is_none() {
                    state.mini.geom_save_scheduled.store(false, Ordering::SeqCst);
                    false
                } else {
                    true
                }
            };
            if !more_pending {
                return;
            }
        }
    });
}

/// Place a popup/window of logical size `(w, h)` near cursor `(cx, cy)` without occluding
/// the text directly under the cursor: prefers below, then above, then right/left, clamped
/// strictly inside the active monitor bounds.
pub fn place_avoiding_cursor(
    ui: &dyn UiHost,
    cx: i32,
    cy: i32,
    w: i32,
    h: i32,
    sw: i32,
    sh: i32,
) -> (i32, i32) {
    let (mx, my, mw, mh, pw, ph, pad, margin) = if let Some(mon) = monitor_rect_at(ui, cx, cy) {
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
            is_primary: false,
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
            is_primary: true,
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
