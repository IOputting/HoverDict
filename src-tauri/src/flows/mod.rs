mod hover;
mod ocr;
mod selection;

pub use hover::{handle_hover_manual_lookup, handle_hover_trigger};
#[cfg(target_os = "linux")]
pub use ocr::present_snip_window;
pub use ocr::{run_ocr_flow, show_selection_overlay};
pub use selection::handle_selection_gesture;

use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::core::text::truncate_chars;
use crate::platform::cursor::query_pointer_fast;
use crate::platform::selection as sel_platform;
#[cfg(target_os = "linux")]
use crate::platform::send_notification;
use crate::state::{AppState, MAX_SELECTION_CHARS};
use crate::window::{hide_mini, maybe_stop_tts, query_in_mini, show_managed_window, toggle_mini};
pub fn handle_selection_hotkey_tap(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        run_translate_selection(app, false).await;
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
    if st.selection.probe_inflight.load(Ordering::SeqCst) {
        for _ in 0..11 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if !st.selection.probe_inflight.load(Ordering::SeqCst) {
                break;
            }
        }
    }
    let cached_pending = st
        .selection
        .take_pending_for_trigger(Duration::from_secs(15));
    #[cfg(not(target_os = "linux"))]
    let recent_gesture = st.selection.last_gesture_within(Duration::from_secs(3));
    #[cfg(target_os = "linux")]
    let recent_gesture = false;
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
            let t = tokio::task::spawn_blocking(move || {
                let ctx = sel_platform::capture_target_ctx(None);
                if use_copy_fallback {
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
            let t = apply_linux_hotkey_filter(
                t,
                allow_copy_fallback,
                MAX_SELECTION_CHARS,
                |norm| {
                    st.selection
                        .accept_linux_hotkey_selection(norm, Duration::from_secs(6))
                },
                |norm| st.selection.set_last_primary_text(norm),
            );
            (t, None)
        }
    };
    if !txt.is_empty() {
        let query = truncate_chars(&txt, MAX_SELECTION_CHARS);
        if st.config_snapshot().selection_overlay_replace {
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
            crate::platform::ipc::cleanup_runtime();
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
            let (pop_recent, hover_recent, overlay_recent, mini_recent) = st.recent_popup_clicks();

            if !pop_recent {
                st.selection.clear_pending();
            }

            for (label, recent) in [
                ("pop", pop_recent),
                ("hover", hover_recent),
                ("overlay", overlay_recent),
            ] {
                if label == "overlay" && st.overlay.pinned.load(Ordering::SeqCst) {
                    continue;
                }
                if !recent {
                    if let Some(w) = app_m.get_webview_window(label) {
                        if w.is_visible().unwrap_or(false) {
                            if label == "overlay" {
                                st.overlay.reset();
                                let _ = w.destroy();
                            } else {
                                if label == "hover" {
                                    st.hover.seq.fetch_add(1, Ordering::SeqCst);
                                    st.hover.card_hovered.store(false, Ordering::SeqCst);
                                    maybe_stop_tts(&st);
                                }
                                let _ = w.hide();
                            }
                        }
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
            st.hover.card_hovered.store(false, Ordering::SeqCst);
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
        st.hover.seq.fetch_add(1, Ordering::SeqCst);
        st.hover.card_hovered.store(false, Ordering::SeqCst);
        for label in ["pop", "hover", "overlay"] {
            if label == "overlay" && st.overlay.pinned.load(Ordering::SeqCst) {
                continue;
            }
            if let Some(w) = app_m.get_webview_window(label) {
                if w.is_visible().unwrap_or(false) {
                    if label == "overlay" {
                        st.overlay.reset();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_selection_read_matrix() {
        // Cached pending selection always wins regardless of platform or fallback flags.
        assert_eq!(
            plan_selection_read(
                Some(("hello".into(), Some([1, 2, 3, 4]))),
                false,
                false,
                false
            ),
            SelectionReadPlan::UseCached("hello".into(), Some([1, 2, 3, 4]))
        );

        // Explicit copy fallback (e.g. multi-key hotkey) always reads with copy fallback.
        assert_eq!(
            plan_selection_read(None, true, false, false),
            SelectionReadPlan::ReadWithCopyFallback
        );
        assert_eq!(
            plan_selection_read(None, true, true, false),
            SelectionReadPlan::ReadWithCopyFallback
        );

        // Single-modifier tap (`allow_copy_fallback = false`) right after a selection gesture:
        // non-Linux upgrades to copy fallback (avoiding the Ctrl-after-drag race),
        // while Linux stays passive (PRIMARY selection).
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

        // Bare single-modifier tap (`allow_copy_fallback = false`) with stale PRIMARY -> dropped.
        let dropped = apply_linux_hotkey_filter(
            "stale text".into(),
            false,
            100,
            |_| false,
            |s| recorded.push(s),
        );
        assert!(dropped.is_empty());
        assert!(recorded.is_empty());

        // Bare single-modifier tap with fresh gesture or new PRIMARY -> accepted.
        let accepted = apply_linux_hotkey_filter(
            "fresh text".into(),
            false,
            100,
            |s| s == "fresh text",
            |s| recorded.push(s),
        );
        assert_eq!(accepted, "fresh text");
        assert!(recorded.is_empty());

        // Explicit copy fallback (`allow_copy_fallback = true`) always accepts and records.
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
}
