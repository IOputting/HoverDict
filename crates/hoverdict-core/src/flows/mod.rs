mod hover;
mod ocr;
mod selection;

pub use hover::{
    handle_hover_manual_lookup, handle_hover_selection_lookup, handle_hover_trigger,
    handle_toggle_hover_free,
};
pub use ocr::{
    refresh_last_ocr_region, reset_overlay_service_stats, run_ocr_flow, run_screenshot_copy_flow,
    show_selection_overlay,
};
pub use selection::handle_selection_gesture;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::core::text::truncate_chars;
use crate::platform::cursor::query_pointer_fast;
use crate::platform::selection as sel_platform;
#[cfg(target_os = "linux")]
use crate::platform::send_notification;
use crate::state::MAX_RAW_SELECTION_CHARS;
use crate::ui_host::{AppContext, UiEvent, WindowId};

pub fn handle_selection_hotkey_tap(ctx: Arc<AppContext>) {
    start_selection(ctx, false, None);
}

pub fn handle_tray_translate_selection(ctx: &Arc<AppContext>) {
    let ctx_run = Arc::clone(ctx);
    crate::runtime::spawn(async move {
        run_tray_translate_selection(ctx_run).await;
    });
}

async fn run_tray_translate_selection(ctx: Arc<AppContext>) {
    #[cfg(target_os = "linux")]
    {
        if ctx.ui.is_window_visible(WindowId::Pop) {
            ctx.ui.hide_window(WindowId::Pop);
        }
        let blacklist = ctx.state.config_snapshot().app_blacklist.clone();
        if !blacklist.is_empty() {
            let bl = blacklist.clone();
            let blocked = tokio::task::spawn_blocking(move || {
                crate::platform::is_app_blacklisted(&bl)
            })
            .await
            .unwrap_or(true);
            if blocked {
                return;
            }
        }
        if let Some((txt, rect)) = ctx
            .state
            .selection
            .take_permitted(Duration::from_secs(30), &blacklist)
        {
            if rect.is_some() {
                present_selection(&ctx, &txt, rect).await;
            } else {
                ctx.query_in_mini(&truncate_chars(&txt, MAX_RAW_SELECTION_CHARS));
            }
            return;
        }
        let txt = tokio::task::spawn_blocking(|| sel_platform::read_passive(None))
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        if txt.is_empty() {
            ctx.ui.emit(UiEvent::ShowToast {
                message: "未检测到选中文字，请先选中文字后重试".into(),
                active: false,
            });
            return;
        }
        ctx.state
            .selection
            .set_last_primary_text(truncate_chars(&txt, MAX_RAW_SELECTION_CHARS));
        // Without a validated text rectangle (cursor is on the top bar/tray), open MiniWindow
        // instead of spawning an in-place overlay over the tray menu.
        ctx.query_in_mini(&truncate_chars(&txt, MAX_RAW_SELECTION_CHARS));
    }

    #[cfg(not(target_os = "linux"))]
    {
    let blacklist = ctx.state.config_snapshot().app_blacklist.clone();
    let snap = ctx
        .state
        .selection
        .take_tray_snapshot(Duration::from_secs(30), &blacklist);

    let fallback_target = if snap.as_ref().and_then(|s| s.target).is_none() {
        tokio::task::spawn_blocking(|| {
            sel_platform::last_external_foreground(Duration::from_secs(120))
                .or_else(sel_platform::external_foreground_id)
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };

    let target_pair = snap.as_ref().and_then(|s| s.target).or(fallback_target);
    let cached_text = snap.and_then(|s| s.cached_text);

    crate::core::log::info(
        "selection",
        &format!(
            "tray translate_selection: has_target={} has_cached={}",
            target_pair.is_some(),
            cached_text.is_some(),
        ),
    );

    if ctx.ui.is_window_visible(WindowId::Pop) {
        ctx.ui.hide_window(WindowId::Pop);
    }

    let Some((target_win, target_pid)) = target_pair else {
        ctx.ui.emit(UiEvent::ShowToast {
            message: "请回到原窗口重新选中文字并按划词快捷键".into(),
            active: false,
        });
        return;
    };

    // Fast path: if we already have a validated cached selection bound to this exact
    // external target and gesture before the tray menu opened, verify the target is still
    // valid and present it directly without fighting OS menu focus restoration.
    if let Some((txt, rect)) = cached_text {
        let valid = tokio::task::spawn_blocking(move || {
            sel_platform::is_valid_external_target(target_win, target_pid)
        })
        .await
        .unwrap_or(false);
        if valid {
            present_selection(&ctx, &txt, rect).await;
            return;
        }
    }

    // Live-read path (e.g. keyboard selection with no mouse-gesture cache):
    // wait briefly for the tray menu to dismiss and foreground focus to return to the
    // original external window, then read from that verified target only.
    let mut fg_matched = false;
    for attempt in 0..8 {
        let matched = tokio::task::spawn_blocking(move || {
            #[cfg(target_os = "windows")]
            {
                let cur = sel_platform::external_foreground_id();
                if cur == Some((target_win, target_pid)) {
                    return true;
                }
                if attempt == 0 || attempt == 2 || attempt == 4 {
                    return sel_platform::restore_external_foreground(target_win, target_pid);
                }
                false
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = attempt;
                sel_platform::external_foreground_id() == Some((target_win, target_pid))
            }
        })
        .await
        .unwrap_or(false);
        if matched {
            fg_matched = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(35)).await;
    }

    if !fg_matched {
        crate::core::log::info(
            "selection",
            &format!("tray translate_selection aborted: target not restored (pid={target_pid})"),
        );
        ctx.ui.emit(UiEvent::ShowToast {
            message: "请回到原窗口重新选中文字并按划词快捷键".into(),
            active: false,
        });
        return;
    }

    // Give the restored target window a brief moment for child-control focus to settle
    // before querying UIA / sending copy fallback.
    #[cfg(target_os = "windows")]
    tokio::time::sleep(Duration::from_millis(65)).await;

    #[cfg(target_os = "macos")]
    let probe_anchor = ctx
        .state
        .selection
        .recent_gesture_anchor(Duration::from_secs(10));
    #[cfg(not(target_os = "macos"))]
    let probe_anchor: Option<(i32, i32)> = None;

    let (txt, sel_rect) = tokio::task::spawn_blocking(move || {
        if crate::platform::is_app_blacklisted(&blacklist) {
            return (String::new(), None);
        }
        let tctx = sel_platform::capture_target_ctx(probe_anchor);
        #[cfg(target_os = "macos")]
        if tctx.pid != target_pid {
            return (String::new(), None);
        }
        #[cfg(not(target_os = "macos"))]
        if tctx.hwnd != target_win || tctx.pid != target_pid {
            return (String::new(), None);
        }
        sel_platform::read_for_trigger(Some(&tctx), true)
    })
    .await
    .unwrap_or_default();

    if txt.is_empty() {
        crate::core::log::info(
            "selection",
            &format!("tray translate_selection read empty (pid={target_pid})"),
        );
        ctx.ui.emit(UiEvent::ShowToast {
            message: "未检测到选中文字，请先选中文字后重试".into(),
            active: false,
        });
        return;
    }

    // If no exact text bounds are available (e.g. keyboard selection or copy fallback),
    // avoid spawning an overlay on top of the taskbar/menu bar; open MiniWindow instead
    // unless we have a recent drag/consumed rect for this selection.
    let effective_rect = sel_rect.or_else(|| {
        let drag_span = ctx
            .state
            .selection
            .recent_drag_span(Duration::from_secs(20));
        let consumed_rect = ctx
            .state
            .selection
            .recent_consumed_rect(Duration::from_secs(20));
        resolve_fallback_selection_rect(drag_span, consumed_rect, None, &txt)
    });
    if effective_rect.is_some() {
        present_selection(&ctx, &txt, effective_rect).await;
    } else {
        ctx.query_in_mini(&truncate_chars(&txt, MAX_RAW_SELECTION_CHARS));
    }
    }
}

fn start_selection(
    ctx: Arc<AppContext>,
    allow_copy_fallback: bool,
    fallback_anchor: Option<(i32, i32)>,
) {
    #[cfg(target_os = "macos")]
    let origin = crate::platform::apple::pid();
    crate::runtime::spawn(async move {
        run_translate_selection(
            ctx,
            allow_copy_fallback,
            fallback_anchor,
            #[cfg(target_os = "macos")]
            origin,
        )
        .await;
    });
}

fn start_lookup_selection(ctx: Arc<AppContext>, fallback_anchor: Option<(i32, i32)>) {
    #[cfg(target_os = "macos")]
    let origin = crate::platform::apple::pid();
    crate::runtime::spawn(async move {
        if let Some((txt, sel_rect)) = read_selected_text(
            &ctx,
            true,
            fallback_anchor,
            #[cfg(target_os = "macos")]
            origin,
        )
        .await
        {
            handle_hover_selection_lookup(Arc::clone(&ctx), txt, sel_rect);
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
enum SelectionReadPlan {
    UseCached(String, Option<[i32; 4]>),
    ReadWithCopyFallback,
    ReadPassive,
}

fn plan_selection_read(
    cached_pending: Option<(String, Option<[i32; 4]>)>,
    allow_copy_fallback: bool,
    is_linux: bool,
    recent_gesture: bool,
) -> SelectionReadPlan {
    if let Some((text, rect)) = cached_pending {
        return SelectionReadPlan::UseCached(text, rect);
    }
    let effective_copy_fallback = if is_linux {
        allow_copy_fallback
    } else {
        allow_copy_fallback || recent_gesture
    };
    if effective_copy_fallback {
        SelectionReadPlan::ReadWithCopyFallback
    } else {
        SelectionReadPlan::ReadPassive
    }
}

#[cfg(any(target_os = "linux", test))]
fn apply_linux_hotkey_filter(
    raw_text: String,
    allow_copy_fallback: bool,
    max_chars: usize,
    accept_recent_or_new: impl FnOnce(&str) -> bool,
    record_primary: impl FnOnce(String),
) -> String {
    if !allow_copy_fallback && !raw_text.is_empty() {
        let norm = truncate_chars(&raw_text, max_chars);
        if accept_recent_or_new(&norm) {
            norm
        } else {
            String::new()
        }
    } else {
        if !raw_text.is_empty() {
            record_primary(truncate_chars(&raw_text, max_chars));
        }
        raw_text
    }
}

fn resolve_fallback_selection_rect(
    recent_drag_span: Option<[i32; 4]>,
    recent_consumed_rect: Option<[i32; 4]>,
    fallback_anchor: Option<(i32, i32)>,
    text: &str,
) -> Option<[i32; 4]> {
    if let Some(span) = recent_drag_span {
        if let Some(r) = selection::compute_selection_rect(Some(span), None, None, text) {
            return Some(r);
        }
    }
    if let Some(r) = recent_consumed_rect {
        return Some(r);
    }
    fallback_anchor.map(|(gx, gy)| selection::estimate_selection_rect(gx, gy, text))
}

async fn read_selected_text(
    ctx: &Arc<AppContext>,
    allow_copy_fallback: bool,
    fallback_anchor: Option<(i32, i32)>,
    #[cfg(target_os = "macos")] origin: u32,
) -> Option<(String, Option<[i32; 4]>)> {
    #[cfg(target_os = "macos")]
    if origin == 0 || origin != crate::platform::apple::pid() {
        return None;
    }
    let initial_bl = ctx.state.config_snapshot().app_blacklist.clone();
    if !initial_bl.is_empty() {
        let blocked = tokio::task::spawn_blocking(move || {
            crate::platform::is_app_blacklisted(&initial_bl)
        })
        .await
        .unwrap_or(false);
        if blocked {
            return None;
        }
    }
    if ctx.ui.is_window_visible(WindowId::Pop) {
        ctx.ui.hide_window(WindowId::Pop);
    }

    let st = &ctx.state;
    #[cfg(not(target_os = "macos"))]
    let origin_window = tokio::task::spawn_blocking(sel_platform::foreground_id)
        .await
        .ok()
        .flatten();
    st.selection
        .wait_for_probe(Duration::from_millis(850))
        .await;
    #[cfg(not(target_os = "macos"))]
    let gesture = st.selection.current_gesture_id();
    #[cfg(not(target_os = "macos"))]
    {
        let cur_window = tokio::task::spawn_blocking(sel_platform::foreground_id)
            .await
            .ok()
            .flatten();
        if cur_window != origin_window || !st.selection.prepare_shortcut(gesture, origin_window) {
            return None;
        }
    }
    #[cfg(not(target_os = "macos"))]
    let cached_pending = st
        .selection
        .take_permitted(Duration::from_secs(15), &st.config_snapshot().app_blacklist);
    #[cfg(not(target_os = "linux"))]
    let recent_gesture = st.selection.last_gesture_within(Duration::from_secs(15));
    #[cfg(target_os = "linux")]
    let recent_gesture = false;
    // A keyboard action must not reuse an earlier selection from another app.
    #[cfg(target_os = "macos")]
    let cached_pending = None;
    let plan = plan_selection_read(
        cached_pending,
        allow_copy_fallback,
        cfg!(target_os = "linux"),
        recent_gesture,
    );

    let (txt, sel_rect) = match plan {
        SelectionReadPlan::UseCached(t, r) => (t, r),
        SelectionReadPlan::ReadWithCopyFallback | SelectionReadPlan::ReadPassive => {
            let use_copy_fallback = matches!(plan, SelectionReadPlan::ReadWithCopyFallback);
            let blacklist = st.config_snapshot().app_blacklist.clone();
            #[cfg(not(target_os = "linux"))]
            let probe_cursor = fallback_anchor
                .or_else(|| st.selection.recent_gesture_anchor(Duration::from_secs(6)));
            #[cfg(target_os = "linux")]
            let probe_cursor: Option<(i32, i32)> = None;
            let (t, rect) = tokio::task::spawn_blocking(move || {
                if crate::platform::is_app_blacklisted(&blacklist) {
                    return (String::new(), None);
                }
                let tctx = sel_platform::capture_target_ctx(probe_cursor);
                #[cfg(target_os = "macos")]
                if origin == 0 || tctx.pid != origin {
                    return (String::new(), None);
                }
                sel_platform::read_for_trigger(Some(&tctx), use_copy_fallback)
            })
            .await
            .unwrap_or_default();
            #[cfg(target_os = "linux")]
            if !allow_copy_fallback
                && st.selection.foreign_primary(
                    gesture,
                    origin_window,
                    &truncate_chars(&t, MAX_RAW_SELECTION_CHARS),
                )
            {
                return None;
            }
            #[cfg(target_os = "linux")]
            let t = apply_linux_hotkey_filter(
                t,
                allow_copy_fallback,
                MAX_RAW_SELECTION_CHARS,
                |norm| {
                    st.selection
                        .accept_linux_hotkey_selection(norm, Duration::from_secs(6))
                },
                |norm| st.selection.set_last_primary_text(norm),
            );
            (t, rect)
        }
    };
    #[cfg(not(target_os = "macos"))]
    {
        let final_window = tokio::task::spawn_blocking(sel_platform::foreground_id)
            .await
            .ok()
            .flatten();
        if gesture != st.selection.current_gesture_id() || final_window != origin_window {
            return None;
        }
    }
    #[cfg(target_os = "macos")]
    if origin != crate::platform::apple::pid() {
        return None;
    }
    let final_bl = st.config_snapshot().app_blacklist.clone();
    let final_blocked = if final_bl.is_empty() {
        false
    } else {
        tokio::task::spawn_blocking(move || crate::platform::is_app_blacklisted(&final_bl))
            .await
            .unwrap_or(false)
    };
    if txt.is_empty() || final_blocked {
        #[cfg(target_os = "macos")]
        crate::core::log::info(
            "selection",
            &format!("macOS shortcut selection read empty (origin_pid={origin})"),
        );
        None
    } else {
        let sel_rect = sel_rect.or_else(|| {
            let effective_anchor = fallback_anchor
                .or_else(|| st.selection.recent_gesture_anchor(Duration::from_secs(3)));
            #[cfg(target_os = "macos")]
            let (drag_span, consumed_rect) = if recent_gesture {
                (
                    st.selection.recent_drag_span(Duration::from_secs(6)),
                    st.selection.recent_consumed_rect(Duration::from_secs(6)),
                )
            } else {
                (None, None)
            };
            #[cfg(not(target_os = "macos"))]
            let (drag_span, consumed_rect) = (
                st.selection.recent_drag_span(Duration::from_secs(20)),
                st.selection.recent_consumed_rect(Duration::from_secs(20)),
            );
            resolve_fallback_selection_rect(drag_span, consumed_rect, effective_anchor, &txt)
        });
        Some((txt, sel_rect))
    }
}

async fn run_translate_selection(
    ctx: Arc<AppContext>,
    allow_copy_fallback: bool,
    fallback_anchor: Option<(i32, i32)>,
    #[cfg(target_os = "macos")] origin: u32,
) {
    if let Some((txt, sel_rect)) = read_selected_text(
        &ctx,
        allow_copy_fallback,
        fallback_anchor,
        #[cfg(target_os = "macos")]
        origin,
    )
    .await
    {
        present_selection(&ctx, &txt, sel_rect).await;
    }
}

async fn present_selection(ctx: &Arc<AppContext>, text: &str, rect: Option<[i32; 4]>) {
    let bounded = truncate_chars(text, MAX_RAW_SELECTION_CHARS);
    if ctx.state.config_snapshot().selection_overlay_replace {
        show_selection_overlay(ctx, bounded, rect).await;
    } else {
        ctx.query_in_mini(&bounded);
    }
}

pub fn handle_mouse_gesture(
    ctx: Arc<AppContext>,
    action: String,
    start_pos: Option<(i32, i32)>,
) {
    if action.is_empty() {
        return;
    }
    crate::runtime::spawn(async move {
        let blacklist = ctx.state.config_snapshot().app_blacklist.clone();
        if !blacklist.is_empty() {
            let blocked = tokio::task::spawn_blocking(move || {
                crate::platform::is_app_blacklisted(&blacklist)
            })
            .await
            .unwrap_or(true);
            if blocked {
                return;
            }
        }
        match action.replace('-', "_").as_str() {
            "translate_selection" => start_selection(Arc::clone(&ctx), true, start_pos),
            "lookup_selection" => start_lookup_selection(Arc::clone(&ctx), start_pos),
            _ => handle_action(&ctx, &action, None),
        }
    });
}

pub fn handle_action(ctx: &Arc<AppContext>, action: &str, payload: Option<String>) {
    let norm = action.replace('-', "_");
    match norm.as_str() {
        "toggle_mini" => ctx.ui.toggle_mini(),
        "show_mini" => ctx.ui.show_managed_window(WindowId::Mini),
        "translate_selection" => {
            start_selection(Arc::clone(ctx), true, None);
        }
        "lookup_selection" => {
            start_lookup_selection(Arc::clone(ctx), None);
        }
        "ocr_translate" => run_ocr_flow(Arc::clone(ctx), false),
        "ocr_silent" => run_ocr_flow(Arc::clone(ctx), true),
        "screenshot_copy" => run_screenshot_copy_flow(Arc::clone(ctx)),
        "ocr_refresh_last" => refresh_last_ocr_region(Arc::clone(ctx)),
        "toggle_hover_free" => handle_toggle_hover_free(ctx),
        "query" => {
            if let Some(t) = payload {
                ctx.query_in_mini(&t);
            }
        }
        "settings" => ctx.ui.show_managed_window(WindowId::Settings),
        "grant_input_perm" => {
            #[cfg(target_os = "linux")]
            {
                crate::runtime::spawn(async move {
                    let ok = tokio::task::spawn_blocking(|| {
                        let user = std::env::var("USER").unwrap_or_default();
                        if user.is_empty() {
                            return false;
                        }
                        std::process::Command::new("pkexec")
                            .args(["usermod", "-aG", "input", &user])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false)
                    })
                    .await
                    .unwrap_or(false);
                    if ok {
                        send_notification(
                            "HoverDict 权限授权成功",
                            "已将当前用户加入 input 组，请注销并重新登录后悬停取词即可生效",
                        );
                    } else {
                        send_notification(
                            "HoverDict 需要 input 权限",
                            "请手动运行: sudo usermod -aG input $USER 并重新登录",
                        );
                    }
                });
            }
        }
        "quit" => ctx.shutdown_and_quit(),
        _ => {}
    }
}

pub fn handle_outside_click(ctx: Arc<AppContext>) {
    let click_gesture_id = ctx.state.selection.current_gesture_id();
    crate::runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(85)).await;
        let ptr_pos = tokio::task::spawn_blocking(query_pointer_fast)
            .await
            .ok()
            .flatten();
        let st = &ctx.state;
        let (pop_recent, hover_recent, overlay_recent, mini_recent) = st.recent_popup_clicks();

        let clicked_shell_tray = {
            let by_point = if let Some((cx, cy)) = ptr_pos {
                tokio::task::spawn_blocking(move || sel_platform::is_shell_or_tray_point(cx, cy))
                    .await
                    .unwrap_or(false)
            } else {
                false
            };
            #[cfg(target_os = "linux")]
            let in_panel_edge = ptr_pos.is_some_and(|(cx, cy)| {
                crate::geometry::monitor_rect_at(ctx.ui.as_ref(), cx, cy).is_some_and(|m| {
                    let edge = (48.0 * crate::geometry::platform_coord_scale(m.scale)).round() as i32;
                    cy - m.y <= edge || (m.y + m.h) - cy <= edge
                })
            });
            #[cfg(not(target_os = "linux"))]
            let in_panel_edge = false;
            by_point || in_panel_edge
        };

        if !pop_recent
            && !clicked_shell_tray
            && !st.selection.is_tray_interaction_recent(Duration::from_secs(20))
        {
            st.selection.clear_pending_for_gesture(click_gesture_id);
        }

        for (id, recent) in [
            (WindowId::Pop, pop_recent),
            (WindowId::Hover, hover_recent),
            (WindowId::Overlay, overlay_recent),
        ] {
            // A fast selection can show a new bubble before the mouse-down
            // cleanup wakes up. Do not dismiss a later gesture's bubble.
            if id == WindowId::Pop && st.selection.current_gesture_id() != click_gesture_id {
                continue;
            }
            if id == WindowId::Overlay && st.overlay.pinned.load(Ordering::SeqCst) {
                continue;
            }
            if id == WindowId::Hover {
                // Cross-check pointer against HoverWindow's real rect so clicking inside
                // the card (e.g. clicking the word to edit or touchpad BTN_TOUCH) never
                // falsely triggers an outside-click close. On Linux Wayland, X11 pointer
                // coordinates freeze over native Wayland windows, so use Slint's live
                // `card_hovered` state instead of a stale X11 coordinate.
                #[cfg(target_os = "linux")]
                let inside_hover = if crate::platform::is_wayland() {
                    st.hover.card_hovered.load(Ordering::SeqCst)
                } else {
                    match (ctx.ui.window_outer_rect(WindowId::Hover), ptr_pos) {
                        (Some((wx, wy, ww, wh, _)), Some((cx, cy))) => {
                            cx >= wx - 8 && cx <= wx + ww + 8 && cy >= wy - 8 && cy <= wy + wh + 8
                        }
                        _ => false,
                    }
                };
                #[cfg(not(target_os = "linux"))]
                let inside_hover = match (ctx.ui.window_outer_rect(WindowId::Hover), ptr_pos) {
                    (Some((wx, wy, ww, wh, _)), Some((cx, cy))) => {
                        cx >= wx - 8 && cx <= wx + ww + 8 && cy >= wy - 8 && cy <= wy + wh + 8
                    }
                    _ => false,
                };
                if inside_hover {
                    continue;
                }
                if !recent && !ctx.ui.is_window_visible(WindowId::Hover) {
                    st.hover.cancel();
                    continue;
                }
            }
            if !recent && ctx.ui.is_window_visible(id) {
                if id == WindowId::Overlay {
                    st.overlay.reset();
                    ctx.ui.destroy_window(WindowId::Overlay);
                } else {
                    if id == WindowId::Hover {
                        st.hover.cancel();
                        ctx.maybe_stop_tts();
                    }
                    ctx.ui.hide_window(id);
                }
            }
        }
        let mini_geom_recent = st.mini.geom_age() < Duration::from_millis(450);
        let mini_pinned = st.mini.pinned.load(Ordering::SeqCst);
        let mini_age = st.mini.shown_age();
        let auto_hide = st.config_snapshot().mini_auto_hide;
        if auto_hide
            && !mini_pinned
            && !mini_recent
            && !mini_geom_recent
            && mini_age > Duration::from_millis(650)
            && ctx.ui.is_window_visible(WindowId::Mini)
            && !ctx.ui.is_window_focused(WindowId::Mini)
            && !ctx.ui.is_window_minimized(WindowId::Mini)
        {
            let inside_frame = match (ctx.ui.window_outer_rect(WindowId::Mini), ptr_pos) {
                (Some((wx, wy, ww, wh, _)), Some((cx, cy))) => {
                    cx >= wx - 16 && cx <= wx + ww + 16 && cy >= wy - 44 && cy <= wy + wh + 16
                }
                _ => false,
            };
            if !inside_frame {
                ctx.ui.hide_mini();
            }
        }
    });
}

pub fn handle_overlay_peek(ctx: Arc<AppContext>, peeking: bool) {
    if ctx.ui.is_window_visible(WindowId::Overlay) {
        if peeking
            && ctx.state.overlay.pinned.load(Ordering::SeqCst)
            && !ctx.ui.is_window_focused(WindowId::Overlay)
        {
            return;
        }
        ctx.ui.emit(UiEvent::OverlayPeek(peeking));
        return;
    }
    if peeking {
        let hover_editing = ctx.state.hover.editing.load(Ordering::SeqCst);
        if !hover_editing {
            ctx.state.hover.cancel();
        }
        for id in [WindowId::Pop, WindowId::Hover] {
            if id == WindowId::Hover && hover_editing {
                continue;
            }
            if ctx.ui.is_window_visible(id) {
                if id == WindowId::Hover {
                    ctx.maybe_stop_tts();
                }
                ctx.ui.hide_window(id);
            }
        }
    }
}

pub fn handle_scroll_wheel(ctx: Arc<AppContext>) {
    let st = &ctx.state;
    #[cfg(target_os = "linux")]
    {
        let hover_editing = st.hover.editing.load(Ordering::SeqCst);
        if !hover_editing {
            st.hover.seq.fetch_add(1, Ordering::SeqCst);
            st.hover.card_hovered.store(false, Ordering::SeqCst);
        }
        for id in [WindowId::Pop, WindowId::Hover] {
            if id == WindowId::Hover && hover_editing {
                continue;
            }
            if ctx.ui.is_window_visible(id) {
                if id == WindowId::Hover {
                    ctx.maybe_stop_tts();
                }
                ctx.ui.hide_window(id);
            }
        }
    }
    if ctx.ui.is_window_visible(WindowId::Overlay)
        && st.config_snapshot().overlay_hide_on_scroll
        && !st.overlay.pinned.load(Ordering::SeqCst)
        && !st.overlay.has_popover.load(Ordering::SeqCst)
    {
        st.overlay.reset();
        ctx.ui.destroy_window(WindowId::Overlay);
    }
}

pub fn handle_dismiss(ctx: Arc<AppContext>) {
    let st = &ctx.state;
    let hover_editing = st.hover.editing.load(Ordering::SeqCst);
    if !hover_editing {
        st.hover.seq.fetch_add(1, Ordering::SeqCst);
        st.hover.card_hovered.store(false, Ordering::SeqCst);
    }
    for id in [WindowId::Pop, WindowId::Hover, WindowId::Overlay] {
        if id == WindowId::Overlay && st.overlay.pinned.load(Ordering::SeqCst) {
            continue;
        }
        if id == WindowId::Hover && hover_editing {
            continue;
        }
        if ctx.ui.is_window_visible(id) {
            if id == WindowId::Overlay {
                st.overlay.reset();
                ctx.ui.destroy_window(WindowId::Overlay);
            } else {
                if id == WindowId::Hover {
                    ctx.maybe_stop_tts();
                }
                ctx.ui.hide_window(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_selection_read_matrix() {
        assert_eq!(
            plan_selection_read(
                Some(("hello".into(), Some([1, 2, 3, 4]))),
                false,
                false,
                false
            ),
            SelectionReadPlan::UseCached("hello".into(), Some([1, 2, 3, 4]))
        );
        assert_eq!(
            plan_selection_read(None, true, false, false),
            SelectionReadPlan::ReadWithCopyFallback
        );
        assert_eq!(
            plan_selection_read(None, true, true, false),
            SelectionReadPlan::ReadWithCopyFallback
        );
        assert_eq!(
            plan_selection_read(None, false, false, true),
            SelectionReadPlan::ReadWithCopyFallback
        );
        assert_eq!(
            plan_selection_read(None, false, false, false),
            SelectionReadPlan::ReadPassive
        );
        assert_eq!(
            plan_selection_read(None, false, true, true),
            SelectionReadPlan::ReadPassive
        );
    }

    #[test]
    fn linux_hotkey_filter_rejects_stale_primary_on_bare_tap() {
        let mut recorded = Vec::<String>::new();
        let dropped = apply_linux_hotkey_filter(
            "stale text".into(),
            false,
            100,
            |_| false,
            |s| recorded.push(s),
        );
        assert!(dropped.is_empty());
        assert!(recorded.is_empty());

        let accepted = apply_linux_hotkey_filter(
            "fresh text".into(),
            false,
            100,
            |s| s == "fresh text",
            |s| recorded.push(s),
        );
        assert_eq!(accepted, "fresh text");
        assert!(recorded.is_empty());

        let forced = apply_linux_hotkey_filter(
            "explicit".into(),
            true,
            100,
            |_| false,
            |s| recorded.push(s),
        );
        assert_eq!(forced, "explicit");
        assert_eq!(recorded, vec!["explicit".to_string()]);
    }

    #[test]
    fn fallback_selection_rect_prefers_original_text_over_gesture_end() {
        // No bounds, drag or anchor: leave the rectangle unknown.
        assert_eq!(resolve_fallback_selection_rect(None, None, None, "hello"), None);

        // 2. When UIA/copy fallback returns None, recent drag span covers the dragged text.
        let from_drag = resolve_fallback_selection_rect(
            Some([200, 300, 420, 304]),
            Some([70, 80, 90, 25]),
            Some((600, 310)),
            "selected sentence",
        )
        .unwrap();
        assert_eq!(from_drag[0], 196);
        assert_eq!(from_drag[1], 294);

        // 3. When no drag span exists, consumed rect is reused.
        assert_eq!(
            resolve_fallback_selection_rect(
                None,
                Some([70, 80, 90, 25]),
                Some((600, 310)),
                "selected sentence",
            ),
            Some([70, 80, 90, 25])
        );

        // 4. Keyboard selection + mouse gesture falls back to gesture start pos (not end pos).
        let from_anchor = resolve_fallback_selection_rect(
            None,
            None,
            Some((250, 300)),
            "hello",
        )
        .unwrap();
        assert!((from_anchor[0] + from_anchor[2] / 2 - 250).abs() <= 2);
        assert!((from_anchor[1] + from_anchor[3] / 2 - 300).abs() <= 2);
    }
}
