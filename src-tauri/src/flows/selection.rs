use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

use crate::core::sync::LockExt;
use crate::core::text::truncate_chars;
use crate::platform::cursor::probe_exact_cursor;
#[cfg(not(target_os = "linux"))]
use crate::platform::selection::TargetCtx;
use crate::platform::selection;
use crate::state::{AppState, PendingSelection, MAX_SELECTION_CHARS};
use crate::window::{clamp_pos_for_app, show_popup_at};
pub fn estimate_selection_rect(cx: i32, cy: i32, text: &str) -> [i32; 4] {
    let chars = text.chars().count() as i32;
    let (est_w, est_h) = if !text.contains('\n') && chars <= 24 {
        ((chars * 9 + 24).clamp(56, 260), 28)
    } else if !text.contains('\n') && chars <= 60 {
        ((chars * 9 + 28).clamp(120, 440), 36)
    } else {
        let lines = text.lines().count().max(((chars + 41) / 42) as usize) as i32;
        ((chars * 9 + 36).clamp(220, 520), (lines * 24 + 14).clamp(52, 220))
    };
    // Preserve signed virtual-screen coordinates (negative on left/top secondary monitors);
    // `show_overlay_rect` clamps strictly inside the target monitor's work area.
    [cx - est_w / 2, cy - est_h / 2, est_w, est_h]
}

fn compute_selection_rect(
    drag_span: Option<[i32; 4]>,
    cursor: Option<(i32, i32)>,
    container_rect: Option<[i32; 4]>,
    text: &str,
) -> Option<[i32; 4]> {
    if let Some([x0, y0, x1, y1]) = drag_span {
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        if dy >= 24 {
            // Multi-line selection (e.g. dragging from top-left to bottom-left of a paragraph):
            // only adopt UIA container_rect when it tightly brackets the drag span.
            let ry = y0.min(y1) - 10;
            let rh = (dy + 28).clamp(48, 680);
            let min_x = x0.min(x1);
            let max_x = x0.max(x1);
            if let Some([cx, _, cw, _]) = container_rect {
                if cw <= 960 && cx <= min_x + 24 && cx + cw >= max_x - 24 {
                    let width = cw.max(dx + 16).clamp(240, 960);
                    return Some([cx, ry, width, rh]);
                }
            }
            let max_line_chars = text
                .lines()
                .map(|l| l.chars().count())
                .max()
                .unwrap_or(text.chars().count()) as i32;
            let est_w = (max_line_chars * 8 + 32).clamp(320, 860);
            let rx = min_x - 4;
            return Some([rx, ry, dx.max(est_w).clamp(280, 960), rh]);
        }
        if dx >= 10 {
            let rx = x0.min(x1) - 4;
            let ry = y0.min(y1) - 6;
            let rw = (dx + 12).clamp(48, 960);
            let rh = (dy + 18).clamp(24, 160);
            return Some([rx, ry, rw, rh]);
        }
    }
    let (cx, cy) = drag_span
        .map(|[_, _, x1, y1]| (x1, y1))
        .or(cursor)?;
    Some(estimate_selection_rect(cx, cy, text))
}

pub fn handle_selection_gesture(
    app_c: AppHandle,
    is_multi_click: bool,
    #[allow(unused_variables)] started_on_text: bool,
    drag_span: Option<[i32; 4]>,
) {
    tauri::async_runtime::spawn(async move {
        for own in ["mini", "settings"] {
            if let Some(w) = app_c.get_webview_window(own) {
                if w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false) {
                    return;
                }
            }
        }
        let st = app_c.state::<AppState>();
        if st.snip.ocr_capturing.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut ts) = st.selection.last_gesture_at.try_lock() {
            *ts = Instant::now();
        }
        struct InflightGuard<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for InflightGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        st.selection.probe_inflight.store(true, Ordering::SeqCst);
        let _inflight_guard = InflightGuard(&st.selection.probe_inflight);
        let blacklist = st.config.lock_safe().app_blacklist.clone();
        if !blacklist.is_empty() {
            let blocked = tokio::task::spawn_blocking(move || {
                crate::platform::is_app_blacklisted(&blacklist)
            })
            .await
            .unwrap_or(false);
            if blocked {
                return;
            }
        }

        #[cfg(target_os = "linux")]
        {
            let delay = if is_multi_click { 35 } else { 50 };
            tokio::time::sleep(Duration::from_millis(delay)).await;

            let prev_text = st.selection.last_primary_text.lock_safe().clone();

            let (text_res, pos_res) = tokio::join!(
                tokio::task::spawn_blocking(|| selection::read_passive(None)),
                tokio::task::spawn_blocking(probe_exact_cursor),
            );
            let mut text = text_res.ok().flatten().unwrap_or_default();
            if text.is_empty() || (!prev_text.is_empty() && text == prev_text) {
                tokio::time::sleep(Duration::from_millis(65)).await;
                if let Ok(Some(next_txt)) =
                    tokio::task::spawn_blocking(|| selection::read_passive(None)).await
                {
                    if !next_txt.is_empty() {
                        text = next_txt;
                    }
                }
            }
            if text.is_empty() {
                return;
            }
            let text = truncate_chars(&text, MAX_SELECTION_CHARS);
            // Record that a real drag/double-click gesture just occurred while PRIMARY is non-empty,
            // so tapping the selection hotkey immediately after re-selecting the SAME sentence works.
            if let Ok(mut ts) = st.selection.last_gesture_at.try_lock() {
                *ts = Instant::now();
            }
            {
                let mut prev = st.selection.last_primary_text.lock_safe();
                if *prev == text {
                    return;
                }
                *prev = text.clone();
            }
            let cur_xy = pos_res.as_ref().ok().and_then(|o| o.map(|(x, y, _, _)| (x, y)));
            let sel_rect = compute_selection_rect(drag_span, cur_xy, None, &text);
            *st.selection.pending.lock_safe() = PendingSelection::Ready {
                text,
                at: Instant::now(),
                rect: sel_rect,
            };
            if st.config.lock_safe().selection_popup_enabled() {
                if let Ok(Some((x, y, sw, sh))) = pos_res {
                    let (mut px, mut py) = clamp_pos_for_app(&app_c, x + 6, y + 8, 36, 36, sw, sh);
                    if x >= px - 2 && x <= px + 38 && y >= py - 2 && y <= py + 38 {
                        (px, py) = clamp_pos_for_app(&app_c, x - 44, y - 44, 36, 36, sw, sh);
                    }
                    show_popup_at(&app_c, "pop", px, py);
                    let _ = app_c.emit_to("pop", "pop-show", ());
                }
            }
        }

        #[cfg(not(target_os = "linux"))]
        {
            let delay = if is_multi_click { 40 } else { 38 };
            tokio::time::sleep(Duration::from_millis(delay)).await;

            if st.snip.ocr_capturing.load(Ordering::SeqCst) {
                return;
            }

            let (pos, non_text_fg) = tokio::task::spawn_blocking(|| {
                (probe_exact_cursor(), selection::is_non_text_foreground())
            })
            .await
            .unwrap_or((None, false));

            if non_text_fg {
                return;
            }
            let Some((x, y, sw, sh)) = pos else {
                return;
            };
            let (ctx, likely_text) = tokio::task::spawn_blocking(move || {
                (
                    selection::capture_target_ctx(Some((x, y))),
                    selection::is_likely_text_surface(x, y),
                )
            })
            .await
            .unwrap_or_else(|_| (TargetCtx::empty(Some((x, y))), false));

            let ctx_probe = ctx.clone();
            let mut passive = tokio::task::spawn_blocking(move || {
                selection::read_passive_status(Some(&ctx_probe))
            })
            .await
            .unwrap_or(selection::PassiveSelection::Unavailable);

            if is_multi_click && !matches!(passive, selection::PassiveSelection::Selected(_)) {
                tokio::time::sleep(Duration::from_millis(45)).await;
                let ctx_retry = ctx.clone();
                passive = tokio::task::spawn_blocking(move || {
                    selection::read_passive_status(Some(&ctx_retry))
                })
                .await
                .unwrap_or(selection::PassiveSelection::Unavailable);
            }

            match passive {
                selection::PassiveSelection::Selected(raw_text) => {
                    let text = truncate_chars(&raw_text, MAX_SELECTION_CHARS);
                    {
                        let mut prev = st.selection.last_primary_text.lock_safe();
                        if *prev == text && !started_on_text && (is_multi_click || !likely_text) {
                            return;
                        }
                        *prev = text.clone();
                    }
                    let container_rect = {
                        let ctx_b = ctx.clone();
                        tokio::task::spawn_blocking(move || {
                            selection::read_selection_container_rect(Some(&ctx_b))
                        })
                        .await
                        .ok()
                        .flatten()
                    };
                    let sel_rect = compute_selection_rect(drag_span, Some((x, y)), container_rect, &text);
                    *st.selection.pending.lock_safe() = PendingSelection::Ready {
                        text,
                        at: Instant::now(),
                        rect: sel_rect,
                    };
                }
                selection::PassiveSelection::Empty => {
                    st.selection.last_primary_text.lock_safe().clear();
                    return;
                }
                selection::PassiveSelection::Unavailable => {
                    // Target app/control did not expose selection via UIA/AX.
                    // Verify via terminal-safe copy probe (Ctrl+Insert on Windows, Cmd+C on macOS)
                    // with automatic clipboard restoration BEFORE showing the 「译」 popup so we
                    // never pop up on empty double-clicks/clicks AND reliably catch double-clicks
                    // in apps without UIA/AX support.
                    if started_on_text || likely_text {
                        let ctx_copy = ctx.clone();
                        let probed = tokio::task::spawn_blocking(move || {
                            selection::probe_copy_fallback(Some(&ctx_copy))
                        })
                        .await
                        .ok()
                        .flatten();
                        if let Some(raw_text) = probed.filter(|t| !t.is_empty()) {
                            let text = truncate_chars(&raw_text, MAX_SELECTION_CHARS);
                            *st.selection.last_primary_text.lock_safe() = text.clone();
                            let container_rect = {
                                let ctx_b = ctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    selection::read_selection_container_rect(Some(&ctx_b))
                                })
                                .await
                                .ok()
                                .flatten()
                            };
                            let sel_rect = compute_selection_rect(drag_span, Some((x, y)), container_rect, &text);
                            *st.selection.pending.lock_safe() = PendingSelection::Ready {
                                text,
                                at: Instant::now(),
                                rect: sel_rect,
                            };
                        } else {
                            st.selection.last_primary_text.lock_safe().clear();
                            return;
                        }
                    } else {
                        return;
                    }
                }
            }

            if st.config.lock_safe().selection_popup_enabled() {
                let (mut px, mut py) = clamp_pos_for_app(&app_c, x + 6, y + 8, 36, 36, sw, sh);
                if x >= px - 2 && x <= px + 38 && y >= py - 2 && y <= py + 38 {
                    (px, py) = clamp_pos_for_app(&app_c, x - 44, y - 44, 36, 36, sw, sh);
                }
                show_popup_at(&app_c, "pop", px, py);
                let _ = app_c.emit_to("pop", "pop-show", ());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_rect_preserves_negative_secondary_monitor_coords() {
        // Left/top secondary monitor: negative x and y must never clamp to 0 or 8
        let est = estimate_selection_rect(-1200, -300, "Hello world");
        assert!(est[0] < -1000, "expected negative x on left monitor, got {}", est[0]);
        assert!(est[1] < -200, "expected negative y on top monitor, got {}", est[1]);

        let single = compute_selection_rect(
            Some([-1400, -250, -1100, -245]),
            Some((-1100, -245)),
            None,
            "Hello world",
        )
        .unwrap();
        assert_eq!(single[0], -1404);
        assert_eq!(single[1], -256);

        let multi = compute_selection_rect(
            Some([-1400, -300, -1150, -200]),
            Some((-1150, -200)),
            Some([-1420, -320, 500, 200]),
            "First line\nSecond line",
        )
        .unwrap();
        assert_eq!(multi[0], -1420);
        assert_eq!(multi[1], -310);
    }
}

