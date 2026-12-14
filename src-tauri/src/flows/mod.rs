mod hover;
mod ocr;
mod selection;

pub use hover::{handle_hover_manual_lookup, handle_hover_trigger};
#[cfg(target_os = "linux")]
pub use ocr::present_snip_window;
pub use ocr::{run_ocr_flow, show_selection_overlay};
pub use selection::handle_selection_gesture;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

use crate::core::sync::LockExt;
use crate::core::text::truncate_chars;
use crate::platform::cursor::query_pointer_fast;
use crate::platform::selection as sel_platform;
#[cfg(target_os = "linux")]
use crate::platform::send_notification;
use crate::state::{AppState, PendingSelection, MAX_SELECTION_CHARS};
use crate::window::{hide_mini, maybe_stop_tts, query_in_mini, show_managed_window, toggle_mini};
pub fn handle_selection_hotkey_tap(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        run_translate_selection(app, false).await;
    });
}

async fn run_translate_selection(app_c: AppHandle, allow_copy_fallback: bool) {
    let app_pop = app_c.clone();
    let _ = app_c.run_on_main_thread(move || {
        if let Some(w) = app_pop.get_webview_window("pop") {
            if w.is_visible().unwrap_or(false) {
                let _ = w.hide();
            }
        }
    });

    let st = app_c.state::<AppState>();
    // If the user tapped the selection hotkey immediately after releasing the mouse,
    // wait briefly for the in-flight selection gesture probe to populate `pending_selection`.
    if st.selection_probe_inflight.load(Ordering::SeqCst) {
        for _ in 0..11 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if !st.selection_probe_inflight.load(Ordering::SeqCst) {
                break;
            }
        }
    }
    let cached_pending = {
        let mut guard = st.pending_selection.lock_safe();
        let prev = std::mem::replace(&mut *guard, PendingSelection::None);
        match prev {
            PendingSelection::Ready { text, at, rect }
                if at.elapsed() < Duration::from_secs(15) && !text.is_empty() =>
            {
                Some((text, rect))
            }
            _ => None,
        }
    };

    let (txt, sel_rect) = if let Some((t, r)) = cached_pending {
        #[cfg(not(target_os = "linux"))]
        st.last_primary_text.lock_safe().clear();
        #[cfg(target_os = "linux")]
        {
            *st.last_primary_text.lock_safe() = t.clone();
        }
        (t, r)
    } else {
        #[cfg(not(target_os = "linux"))]
        let effective_copy_fallback = allow_copy_fallback
            || st
                .last_selection_gesture_at
                .try_lock()
                .map(|ts| ts.elapsed() < Duration::from_secs(3))
                .unwrap_or(false);
        #[cfg(target_os = "linux")]
        let effective_copy_fallback = allow_copy_fallback;
        let t = tokio::task::spawn_blocking(move || {
            let ctx = sel_platform::capture_target_ctx(None);
            if effective_copy_fallback {
                sel_platform::read_with_copy_fallback(Some(&ctx)).unwrap_or_default()
            } else {
                sel_platform::read_passive(Some(&ctx)).unwrap_or_default()
            }
        })
        .await
        .unwrap_or_default();
        // On Linux, a bare single-modifier tap (`allow_copy_fallback == false`) must NOT
        // re-trigger on a stale PRIMARY selection from minutes ago — EXCEPT when the user
        // just performed a drag/double-click gesture (< 6s ago) re-selecting the same text.
        #[cfg(target_os = "linux")]
        let t = if !allow_copy_fallback && !t.is_empty() {
            let norm = truncate_chars(&t, MAX_SELECTION_CHARS);
            let recent_gesture = st
                .last_selection_gesture_at
                .try_lock()
                .map(|ts| ts.elapsed() < Duration::from_secs(6))
                .unwrap_or(false);
            let mut prev = st.last_primary_text.lock_safe();
            if *prev == norm && !recent_gesture {
                String::new()
            } else {
                *prev = norm.clone();
                if let Ok(mut ts) = st.last_selection_gesture_at.try_lock() {
                    *ts = Instant::now() - Duration::from_secs(60);
                }
                norm
            }
        } else {
            if !t.is_empty() {
                *st.last_primary_text.lock_safe() = truncate_chars(&t, MAX_SELECTION_CHARS);
            }
            t
        };
        (t, None)
    };
    if !txt.is_empty() {
        let query = truncate_chars(&txt, MAX_SELECTION_CHARS);
        if st.config.lock_safe().selection_overlay_replace {
            show_selection_overlay(&app_c, query, sel_rect).await;
        } else {
            query_in_mini(&app_c, &query);
        }
    }
}

pub fn handle_action(app: &AppHandle, action: &str, payload: Option<String>) {
    let norm = action.replace('-', "_");
    match norm.as_str() {
        "toggle_mini" => toggle_mini(app),
        "show_mini" => show_managed_window(app, "mini"),
        "translate_selection" => {
            let app_c = app.clone();
            tauri::async_runtime::spawn(async move {
                run_translate_selection(app_c, true).await;
            });
        }
        "ocr_translate" => run_ocr_flow(app.clone(), false),
        "ocr_silent" => run_ocr_flow(app.clone(), true),
        "query" => {
            if let Some(t) = payload {
                query_in_mini(app, &t);
            }
        }
        "settings" => show_managed_window(app, "settings"),
        "grant_input_perm" => {
            #[cfg(target_os = "linux")]
            {
                tauri::async_runtime::spawn(async move {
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
        "quit" => {
            crate::core::cache::flush_hover_word_cache();
            crate::core::vocab::flush_pending_writes();
            app.state::<AppState>().capturer.stop();
            let _ = std::fs::remove_file(crate::core::config::runtime_socket_path());
            app.exit(0);
        }
        _ => {}
    }
}


pub fn handle_outside_click(app_c: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(85)).await;
        let ptr_pos = tokio::task::spawn_blocking(query_pointer_fast)
            .await
            .ok()
            .flatten();
        let app_m = app_c.clone();
        let _ = app_c.run_on_main_thread(move || {
            let st = app_m.state::<AppState>();
            let now = Instant::now();
            let (pop_recent, hover_recent, overlay_recent, mini_recent) = st
                .internal_clicks
                .try_lock()
                .map(|m| {
                    let check = |k: &str, ms: u64| {
                        m.get(k)
                            .map(|t| now.duration_since(*t) < Duration::from_millis(ms))
                            .unwrap_or(false)
                    };
                    (
                        check("pop", 220),
                        check("hover", 220),
                        check("overlay", 220),
                        check("mini", 260),
                    )
                })
                .unwrap_or((false, false, false, false));

            if !pop_recent {
                if let Ok(mut pending) = st.pending_selection.try_lock() {
                    *pending = PendingSelection::None;
                }
            }

            for (label, recent) in [
                ("pop", pop_recent),
                ("hover", hover_recent),
                ("overlay", overlay_recent),
            ] {
                if label == "overlay" && st.overlay_pinned.load(Ordering::SeqCst) {
                    continue;
                }
                if !recent {
                    if let Some(w) = app_m.get_webview_window(label) {
                        if w.is_visible().unwrap_or(false) {
                            if label == "overlay" {
                                st.overlay_pinned.store(false, Ordering::SeqCst);
                                *st.latest_overlay_state.lock_safe() = None;
                                st.latest_overlay_blocks.lock_safe().clear();
                                let _ = w.destroy();
                            } else {
                                if label == "hover" {
                                    st.hover_seq.fetch_add(1, Ordering::SeqCst);
                                    st.hover_card_hovered.store(false, Ordering::SeqCst);
                                    maybe_stop_tts(&st);
                                }
                                let _ = w.hide();
                            }
                        }
                    }
                }
            }
            let mini_geom_recent = st
                .mini_geom_at
                .try_lock()
                .map(|t| t.elapsed() < Duration::from_millis(450))
                .unwrap_or(true);
            let mini_pinned = st.mini_pinned.load(Ordering::SeqCst);
            let mini_age = st
                .mini_shown_at
                .try_lock()
                .map(|t| t.elapsed())
                .unwrap_or_default();
            let auto_hide = st
                .config
                .try_lock()
                .map(|c| c.mini_auto_hide)
                .unwrap_or(true);
            if auto_hide
                && !mini_pinned
                && !mini_recent
                && !mini_geom_recent
                && mini_age > Duration::from_millis(650)
            {
                if let Some(w) = app_m.get_webview_window("mini") {
                    if w.is_visible().unwrap_or(false) && !w.is_focused().unwrap_or(false) {
                        let inside_frame = match (w.outer_position(), w.outer_size(), ptr_pos) {
                            (Ok(pos), Ok(sz), Some((cx, cy))) => {
                                #[cfg(target_os = "macos")]
                                let sf = w.scale_factor().unwrap_or(1.0).max(0.5);
                                #[cfg(not(target_os = "macos"))]
                                let sf = 1.0f64;
                                let wx = (pos.x as f64 / sf).round() as i32;
                                let wy = (pos.y as f64 / sf).round() as i32;
                                let ww = (sz.width as f64 / sf).round() as i32;
                                let wh = (sz.height as f64 / sf).round() as i32;
                                cx >= wx - 16
                                    && cx <= wx + ww + 16
                                    && cy >= wy - 44
                                    && cy <= wy + wh + 16
                            }
                            _ => false,
                        };
                        if !inside_frame {
                            hide_mini(&w, &st);
                        }
                    }
                }
            }
        });
    });
}

pub fn handle_overlay_peek(app_c: AppHandle, peeking: bool) {
    let app_m = app_c.clone();
    let _ = app_c.run_on_main_thread(move || {
        let ov_visible = app_m
            .get_webview_window("overlay")
            .map(|w| w.is_visible().unwrap_or(false))
            .unwrap_or(false);
        if ov_visible {
            let _ = app_m.emit_to("overlay", "overlay-peek", peeking);
            return;
        }
        // When overlay is not visible, pressing Space behaves like normal Dismiss for pop/hover.
        if peeking {
            let st = app_m.state::<AppState>();
            st.hover_card_hovered.store(false, Ordering::SeqCst);
            for label in ["pop", "hover"] {
                if let Some(w) = app_m.get_webview_window(label) {
                    if w.is_visible().unwrap_or(false) {
                        let _ = w.hide();
                    }
                }
            }
        }
    });
}

pub fn handle_dismiss(app_c: AppHandle) {
    let app_m = app_c.clone();
    let _ = app_c.run_on_main_thread(move || {
        let st = app_m.state::<AppState>();
        st.hover_seq.fetch_add(1, Ordering::SeqCst);
        st.hover_card_hovered.store(false, Ordering::SeqCst);
        for label in ["pop", "hover", "overlay"] {
            if label == "overlay" && st.overlay_pinned.load(Ordering::SeqCst) {
                continue;
            }
            if let Some(w) = app_m.get_webview_window(label) {
                if w.is_visible().unwrap_or(false) {
                    if label == "overlay" {
                        st.overlay_pinned.store(false, Ordering::SeqCst);
                        *st.latest_overlay_state.lock_safe() = None;
                        st.latest_overlay_blocks.lock_safe().clear();
                        let _ = w.destroy();
                    } else {
                        if label == "hover" {
                            maybe_stop_tts(&st);
                        }
                        let _ = w.hide();
                    }
                }
            }
        }
    });
}
