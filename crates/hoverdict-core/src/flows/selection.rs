use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::core::text::truncate_chars;
use crate::geometry::{clamp_pos_for_host, monitor_scale_at, platform_coord_scale};
use crate::platform::cursor::probe_exact_cursor;
use crate::platform::selection;
#[cfg(not(target_os = "linux"))]
use crate::platform::selection::TargetCtx;
use crate::state::MAX_RAW_SELECTION_CHARS;
use crate::ui_host::{AppContext, UiEvent, WindowId};

fn text_visual_units(text: &str) -> f64 {
    text.chars()
        .map(|c| {
            if c.is_ascii_whitespace() {
                0.35
            } else if c.is_ascii() {
                0.56
            } else {
                1.02
            }
        })
        .sum()
}

pub fn estimate_selection_rect(cx: i32, cy: i32, text: &str) -> [i32; 4] {
    let units = text_visual_units(text);
    let has_nl = text.contains('\n');
    let (est_w, est_h) = if !has_nl && units <= 16.0 {
        (((units * 13.0 + 16.0).round() as i32).clamp(36, 260), 24)
    } else if !has_nl && units <= 38.0 {
        (((units * 13.5 + 22.0).round() as i32).clamp(110, 460), 32)
    } else {
        let max_line_units = text
            .lines()
            .map(text_visual_units)
            .fold(0.0f64, f64::max)
            .max(units.min(34.0));
        let est_w = ((max_line_units * 13.0 + 24.0).round() as i32).clamp(160, 560);
        let chars_per_line = ((est_w - 24) as f64 / 13.0).max(12.0);
        let est_lines = text
            .lines()
            .map(|l| (text_visual_units(l) / chars_per_line).ceil().max(1.0) as i32)
            .sum::<i32>()
            .max(1);
        (est_w, (est_lines * 23 + 14).clamp(44, 280))
    };
    [cx - est_w / 2, cy - est_h / 2, est_w, est_h]
}

/// Reconstruct a selection rectangle anchored to the mouse-up cursor `(x1, y1)` using
/// the Linux evdev drag delta `(dx, dy)` (which gives the exact drag direction & approximate
/// span on Wayland even when X11 pointer doesn't track over native Wayland windows).
#[cfg(any(target_os = "linux", test))]
fn compute_selection_rect_with_drag_delta(
    cursor: (i32, i32),
    evdev_delta: (i32, i32),
    text: &str,
) -> [i32; 4] {
    let (x1, y1) = cursor;
    let (dx_raw, dy_raw) = evdev_delta;
    let [_, _, est_w, est_h] = estimate_selection_rect(x1, y1, text);
    // Evdev mouse deltas are roughly 1.5x..2.5x screen pixels depending on DPI/accel;
    // clamp against the text's visual size so the overlay is neither tiny nor bloated.
    let approx_dx = (dx_raw as f64 * 0.55).round() as i32;
    let approx_dy = (dy_raw as f64 * 0.55).round() as i32;

    let is_multiline = approx_dy.abs() >= 20 || text.contains('\n') || est_h >= 46;
    if is_multiline {
        let w = approx_dx
            .abs()
            .max(est_w)
            .clamp((est_w as f64 * 0.75) as i32, (est_w as f64 * 1.45).max(620.0) as i32)
            .clamp(160, 860);
        let h = approx_dy
            .abs()
            .max(est_h)
            .clamp(est_h.min(48), (est_h as f64 * 1.45).max(320.0) as i32)
            .clamp(40, 620);
        let rx = if dx_raw >= 0 {
            x1 - w + 12
        } else {
            x1 - 12
        };
        let ry = if dy_raw >= 0 {
            y1 - h + 10
        } else {
            y1 - 10
        };
        [rx, ry, w, h]
    } else {
        let w = approx_dx
            .abs()
            .clamp((est_w as f64 * 0.7) as i32, (est_w as f64 * 1.35) as i32)
            .clamp(52, 760);
        let h = est_h.clamp(24, 42);
        let rx = if dx_raw >= 0 {
            x1 - w + 6
        } else {
            x1 - 6
        };
        let ry = y1 - h / 2;
        [rx, ry, w, h]
    }
}

pub(crate) fn compute_selection_rect(
    drag_span: Option<[i32; 4]>,
    cursor: Option<(i32, i32)>,
    container_rect: Option<[i32; 4]>,
    text: &str,
) -> Option<[i32; 4]> {
    if let Some([x0, y0, x1, y1]) = drag_span {
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        if dy >= 24 {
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
            let max_line_units = text
                .lines()
                .map(text_visual_units)
                .fold(0.0f64, f64::max)
                .max(text_visual_units(text).min(36.0));
            let est_w = ((max_line_units * 12.5 + 24.0).round() as i32).clamp(120, 860);
            let rx = min_x - 4;
            return Some([rx, ry, dx.max(est_w).clamp(120, 960), rh]);
        }
        if dx >= 10 {
            let rx = x0.min(x1) - 4;
            let ry = y0.min(y1) - 6;
            let rw = (dx + 12).clamp(48, 960);
            let rh = (dy + 18).clamp(24, 160);
            return Some([rx, ry, rw, rh]);
        }
    }
    let (cx, cy) = drag_span.map(|[_, _, x1, y1]| (x1, y1)).or(cursor)?;
    Some(estimate_selection_rect(cx, cy, text))
}

#[cfg(any(target_os = "macos", test))]
fn intersects_gesture([x, y, w, h]: [i32; 4], [ax, ay, bx, by]: [i32; 4]) -> bool {
    // AX can still report the previous selection when focus is outside an editor.
    // Permit line padding, multi-click line selection, and a mouse-up slightly beyond the margin.
    let is_click = (ax - bx).abs() <= 4 && (ay - by).abs() <= 4;
    let x_pad = if is_click { 64 } else { 32 };
    let y_pad = if is_click { 40 } else { 28 };
    x <= ax.max(bx).saturating_add(x_pad)
        && x + w >= ax.min(bx).saturating_sub(x_pad)
        && y <= ay.max(by).saturating_add(y_pad)
        && y + h >= ay.min(by).saturating_sub(y_pad)
}

fn show_pop_near_cursor(ctx: &Arc<AppContext>, x: i32, y: i32, sw: i32, sh: i32) {
    let cs = platform_coord_scale(monitor_scale_at(ctx.ui.as_ref(), x, y));
    let dx = (6.0 * cs).round() as i32;
    let dy = (8.0 * cs).round() as i32;
    let pad = (2.0 * cs).round() as i32;
    let hit = (38.0 * cs).round() as i32;
    let alt = (44.0 * cs).round() as i32;
    let (mut px, mut py) = clamp_pos_for_host(ctx.ui.as_ref(), x + dx, y + dy, 36, 36, sw, sh);
    if x >= px - pad && x <= px + hit && y >= py - pad && y <= py + hit {
        (px, py) = clamp_pos_for_host(ctx.ui.as_ref(), x - alt, y - alt, 36, 36, sw, sh);
    }
    ctx.ui.show_popup_at(WindowId::Pop, px, py);
    ctx.ui.emit(UiEvent::PopShow);
}

pub fn handle_selection_gesture(
    ctx: Arc<AppContext>,
    is_multi_click: bool,
    #[allow(unused_variables)] started_on_text: bool,
    drag_span: Option<[i32; 4]>,
    #[allow(unused_variables)] evdev_delta: Option<(i32, i32)>,
) {
    for own in [WindowId::Mini, WindowId::Settings] {
        if ctx.ui.is_window_visible(own) && ctx.ui.is_window_focused(own) {
            return;
        }
    }
    if ctx.state.hover.editing.load(Ordering::SeqCst)
        || ctx.state.snip.ocr_capturing.load(Ordering::SeqCst)
        || ctx.state.selection.is_tray_interaction_recent(Duration::from_secs(10))
    {
        return;
    }
    #[cfg(target_os = "macos")]
    let origin = crate::platform::apple::pid();

    // Advance gesture generation and arm the in-flight probe synchronously BEFORE spawning,
    // so an immediately following hotkey tap or right-click mouse gesture always observes
    // and waits for this probe instead of racing ahead of it.
    let gesture_id = ctx.state.selection.begin_gesture();
    #[cfg(target_os = "windows")]
    let initial_window = selection::foreground_id();
    #[cfg(target_os = "windows")]
    ctx.state.selection.bind_window(gesture_id, initial_window);
    #[cfg(target_os = "macos")]
    ctx.state.selection.bind_macos_pid(gesture_id, origin);
    if let Some(span) = drag_span {
        ctx.state.selection.record_drag_span(span);
        #[cfg(not(target_os = "linux"))]
        ctx.state.selection.record_gesture_anchor((span[2], span[3]));
    }
    if ctx.ui.is_window_visible(WindowId::Pop) {
        ctx.ui.hide_window(WindowId::Pop);
    }

    struct ProbeGuard {
        state: Arc<crate::state::AppState>,
        gesture_id: u64,
    }
    impl Drop for ProbeGuard {
        fn drop(&mut self) {
            self.state.selection.end_probe(self.gesture_id);
        }
    }
    ctx.state.selection.begin_probe(gesture_id);
    let inflight_guard = ProbeGuard {
        state: Arc::clone(&ctx.state),
        gesture_id,
    };

    crate::runtime::spawn(async move {
        let _inflight_guard = inflight_guard;
        let st = &ctx.state;
        #[cfg(target_os = "linux")]
        let initial_window = {
            let win = tokio::task::spawn_blocking(selection::foreground_id)
                .await
                .ok()
                .flatten();
            st.selection.bind_window(gesture_id, win);
            win
        };
        let blacklist = st.config_snapshot().app_blacklist.clone();
        if !blacklist.is_empty() {
            let app = tokio::task::spawn_blocking(crate::platform::active_app_name)
                .await.ok().flatten();
            if crate::platform::selection_source_blocked(&blacklist, app.as_deref()) {
                return;
            }
            st.selection.set_source_app(gesture_id, app);
        }

        #[cfg(target_os = "linux")]
        {
            let delay = if is_multi_click { 35 } else { 50 };
            tokio::time::sleep(Duration::from_millis(delay)).await;

            if st.selection.current_gesture_id() != gesture_id {
                return;
            }

            let prev_text = st.selection.last_primary_text();

            let (text_res, pos_res) = tokio::join!(
                tokio::task::spawn_blocking(|| selection::read_passive(None)),
                tokio::task::spawn_blocking(probe_exact_cursor),
            );
            let mut text = text_res.ok().flatten().unwrap_or_default();
            if text.is_empty() || (!prev_text.is_empty() && text == prev_text) {
                tokio::time::sleep(Duration::from_millis(65)).await;
                if st.selection.current_gesture_id() != gesture_id {
                    return;
                }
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
            let text = truncate_chars(&text, MAX_RAW_SELECTION_CHARS);
            let cur_xy = pos_res.as_ref().ok().and_then(|o| o.map(|(x, y, _, _)| (x, y)));
            let sel_rect = if drag_span.is_some() {
                compute_selection_rect(drag_span, cur_xy, None, &text)
            } else if !is_multi_click {
                if let (Some(xy), Some(delta)) = (cur_xy, evdev_delta) {
                    Some(compute_selection_rect_with_drag_delta(xy, delta, &text))
                } else {
                    compute_selection_rect(None, cur_xy, None, &text)
                }
            } else {
                compute_selection_rect(None, cur_xy, None, &text)
            };
            let cur_window = tokio::task::spawn_blocking(selection::foreground_id)
                .await
                .ok()
                .flatten();
            if cur_window != initial_window {
                return;
            }
            if !st
                .selection
                .finish_probe_ready(gesture_id, text, sel_rect, false)
            {
                return;
            }
            if st.config_snapshot().selection_popup_enabled() {
                if let Ok(Some((x, y, sw, sh))) = pos_res {
                    show_pop_near_cursor(&ctx, x, y, sw, sh);
                }
            }
        }

        #[cfg(not(target_os = "linux"))]
        {
            let delay = if is_multi_click { 40 } else { 38 };
            tokio::time::sleep(Duration::from_millis(delay)).await;

            if st.selection.current_gesture_id() != gesture_id
                || st.snip.ocr_capturing.load(Ordering::SeqCst)
            {
                return;
            }

            let (pos, non_text_fg) = tokio::task::spawn_blocking(|| {
                (probe_exact_cursor(), selection::is_non_text_foreground())
            })
            .await
            .unwrap_or((None, false));

            if non_text_fg || st.selection.current_gesture_id() != gesture_id {
                return;
            }
            let Some((x, y, sw, sh)) = pos else {
                return;
            };
            #[cfg(target_os = "macos")]
            let (x, y) = drag_span.map(|[_, _, x, y]| (x, y)).unwrap_or((x, y));
            #[cfg(target_os = "windows")]
            let (tctx, likely_text) = tokio::task::spawn_blocking(move || {
                (
                    selection::capture_target_ctx(Some((x, y))),
                    selection::is_likely_text_surface(x, y),
                )
            })
            .await
            .unwrap_or_else(|_| (TargetCtx::empty(Some((x, y))), false));
            #[cfg(target_os = "macos")]
            let tctx = tokio::task::spawn_blocking(move || {
                selection::capture_target_ctx(Some((x, y)))
            })
            .await
            .unwrap_or_else(|_| TargetCtx::empty(Some((x, y))));

            if st.selection.current_gesture_id() != gesture_id {
                return;
            }

            #[cfg(target_os = "windows")]
            if initial_window != Some((tctx.hwnd, tctx.pid)) { return }
            #[cfg(target_os = "macos")]
            if origin == 0 || tctx.pid != origin {
                return;
            }
            if crate::platform::is_app_blacklisted(&st.config_snapshot().app_blacklist) { return }
            let probe = move |target: TargetCtx| {
                tokio::task::spawn_blocking(move || {
                    let snapshot = selection::read_snapshot(Some(&target));
                    #[cfg(target_os = "macos")]
                    if let (Some(rect), Some(span)) = (snapshot.1, drag_span) {
                        if !intersects_gesture(rect, span) {
                            return (selection::PassiveSelection::Empty, None);
                        }
                    }
                    snapshot
                })
            };
            let mut snapshot = probe(tctx.clone())
                .await
                .unwrap_or((selection::PassiveSelection::Unavailable, None));

            if st.selection.current_gesture_id() != gesture_id {
                return;
            }

            if (is_multi_click || cfg!(target_os = "macos"))
                && !matches!(
                    snapshot.0,
                    selection::PassiveSelection::Selected(_) | selection::PassiveSelection::Denied
                )
            {
                tokio::time::sleep(Duration::from_millis(45)).await;
                if st.selection.current_gesture_id() != gesture_id {
                    return;
                }
                #[allow(unused_mut)]
                let mut retry_ctx = tctx.clone();
                // On macOS, if the user released a drag slightly past the text margin,
                // probe the midpoint of the drag span so AX hit-testing lands directly on text.
                #[cfg(target_os = "macos")]
                if let Some([x0, y0, x1, y1]) = drag_span {
                    retry_ctx.cursor = Some(((x0 + x1) / 2, (y0 + y1) / 2));
                }
                snapshot = probe(retry_ctx)
                    .await
                    .unwrap_or((selection::PassiveSelection::Unavailable, None));
                if st.selection.current_gesture_id() != gesture_id {
                    return;
                }
            }

            #[cfg(target_os = "macos")]
            if crate::platform::apple::pid() != origin {
                return;
            }
            #[cfg(target_os = "windows")]
            if selection::foreground_id() != initial_window { return }
            let (passive, exact_rect) = snapshot;
            match passive {
                selection::PassiveSelection::Selected(raw_text) => {
                    let text = truncate_chars(&raw_text, MAX_RAW_SELECTION_CHARS);
                    // A fresh selection gesture may legitimately re-select the same word
                    // (e.g. double-clicking or dragging the same word again after dismissing).
                    if !st.selection.accept_if_changed(&text, true) {
                        return;
                    }
                    let sel_rect = if let Some(rect) = exact_rect {
                        Some(rect)
                    } else {
                        #[cfg(target_os = "macos")]
                        let container_rect = None;
                        #[cfg(not(target_os = "macos"))]
                        let container_rect = {
                            let ctx_b = tctx.clone();
                            tokio::task::spawn_blocking(move || {
                                selection::read_selection_container_rect(Some(&ctx_b))
                            })
                            .await
                            .ok()
                            .flatten()
                        };
                        compute_selection_rect(drag_span, Some((x, y)), container_rect, &text)
                    };
                    if !st
                        .selection
                        .finish_probe_ready(gesture_id, text, sel_rect, true)
                    {
                        return;
                    }
                }
                selection::PassiveSelection::Denied => return,
                #[cfg(target_os = "macos")]
                selection::PassiveSelection::Empty => {
                    if st.selection.current_gesture_id() == gesture_id {
                        st.selection.clear_last_primary_text();
                    }
                    return;
                }
                #[cfg(target_os = "macos")]
                selection::PassiveSelection::Unavailable => return,
                #[cfg(target_os = "windows")]
                selection::PassiveSelection::Empty | selection::PassiveSelection::Unavailable => {
                    // Many modern Windows apps (Electron, WebView2, Typora, PDF viewers)
                    // expose a stub UIA TextPattern that returns Empty or Unavailable even
                    // when text is highlighted. Fall back to clipboard-preserving copy probe
                    // when the user dragged or double-clicked on a text-bearing surface.
                    let can_probe = match passive {
                        selection::PassiveSelection::Unavailable
                        | selection::PassiveSelection::Empty => started_on_text || likely_text,
                        _ => false,
                    };
                    if can_probe {
                        if st.selection.current_gesture_id() != gesture_id {
                            return;
                        }
                        if crate::platform::is_app_blacklisted(&st.config_snapshot().app_blacklist) {
                            return;
                        }
                        let ctx_copy = tctx.clone();
                        let probed = tokio::task::spawn_blocking(move || {
                            selection::probe_copy_fallback(Some(&ctx_copy))
                        })
                        .await
                        .ok()
                        .flatten();
                        if st.selection.current_gesture_id() != gesture_id {
                            return;
                        }
                        if selection::foreground_id() != initial_window {
                            return;
                        }
                        if let Some(raw_text) = probed.filter(|t| !t.is_empty()) {
                            let text = truncate_chars(&raw_text, MAX_RAW_SELECTION_CHARS);
                            st.selection.set_last_primary_text(text.clone());
                            let container_rect = {
                                let ctx_b = tctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    selection::read_selection_container_rect(Some(&ctx_b))
                                })
                                .await
                                .ok()
                                .flatten()
                            };
                            let sel_rect = compute_selection_rect(
                                drag_span,
                                Some((x, y)),
                                container_rect,
                                &text,
                            );
                            if !st
                                .selection
                                .finish_probe_ready(gesture_id, text, sel_rect, true)
                            {
                                return;
                            }
                        } else {
                            if st.selection.current_gesture_id() == gesture_id {
                                st.selection.clear_last_primary_text();
                            }
                            return;
                        }
                    } else {
                        if st.selection.current_gesture_id() == gesture_id {
                            st.selection.clear_last_primary_text();
                        }
                        return;
                    }
                }
            }

            if st.selection.current_gesture_id() != gesture_id {
                return;
            }
            #[cfg(target_os = "macos")]
            if crate::platform::apple::pid() != origin {
                st.selection.clear_pending_for_gesture(gesture_id);
                return;
            }
            if st.config_snapshot().selection_popup_enabled() {
                show_pop_near_cursor(&ctx, x, y, sw, sh);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_ax_rejects_distant_old_selection_and_accepts_reverse_drag() {
        let rect = [-900, 100, 180, 30];
        assert!(intersects_gesture(rect, [-700, 120, -901, 110]));
        assert!(intersects_gesture(rect, [-801, 119, -801, 119]));
        assert!(!intersects_gesture(rect, [100, 100, 101, 100]));
        assert!(!intersects_gesture(rect, [-800, 200, -870, 230]));
    }

    #[test]
    fn selection_rect_preserves_negative_secondary_monitor_coords() {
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

    #[test]
    fn selection_rect_with_drag_delta_anchors_by_direction() {
        // Left-to-right drag: anchor right edge near release x=1000 so rect extends left
        let ltr = compute_selection_rect_with_drag_delta((1000, 500), (400, 0), "Hello world example");
        assert!(ltr[0] < 1000 && ltr[0] + ltr[2] >= 990 && ltr[0] + ltr[2] <= 1015);

        // Right-to-left drag: anchor left edge near release x=600 so rect extends right
        let rtl = compute_selection_rect_with_drag_delta((600, 500), (-400, 0), "Hello world example");
        assert!(rtl[0] >= 585 && rtl[0] <= 605 && rtl[0] + rtl[2] > 650);

        // Multiline downward drag: anchor bottom-right near release (1000, 620)
        let multi = compute_selection_rect_with_drag_delta(
            (1000, 620),
            (500, 180),
            "First line of text\nSecond line of text\nThird line of text",
        );
        assert!(multi[1] < 600 && multi[1] + multi[3] >= 615);
    }
}
