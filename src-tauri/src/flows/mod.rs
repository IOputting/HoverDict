mod hover;
mod ocr;
mod selection;

pub use hover::handle_hover_trigger;
pub use ocr::run_ocr_flow;
pub use selection::handle_selection_gesture;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

use crate::core::sync::LockExt;
use crate::core::text::truncate_chars;
use crate::platform::cursor::query_pointer_fast;
use crate::platform::selection as sel_platform;
#[cfg(target_os = "linux")]
use crate::platform::send_notification;
use crate::state::{AppState, PendingSelection, MAX_SELECTION_CHARS};
use crate::window::{hide_mini, maybe_stop_tts, query_in_mini, show_managed_window, toggle_mini};
pub fn handle_action(app: &AppHandle, action: &str, payload: Option<String>) {
    let norm = action.replace('-', "_");
    match norm.as_str() {
        "toggle_mini" => toggle_mini(app),
        "show_mini" => show_managed_window(app, "mini"),
        "translate_selection" => {
            let app_c = app.clone();
            tauri::async_runtime::spawn(async move {
                let (tx_pop, rx_pop) = tokio::sync::oneshot::channel::<bool>();
                let app_pop = app_c.clone();
                let _ = app_c.run_on_main_thread(move || {
                    let mut was_visible = false;
                    if let Some(w) = app_pop.get_webview_window("pop") {
                        if w.is_visible().unwrap_or(false) {
                            was_visible = true;
                            let _ = w.hide();
                        }
                    }
                    let _ = tx_pop.send(was_visible);
                });
                let pop_was_visible = rx_pop.await.unwrap_or(false);

                let st = app_c.state::<AppState>();
                let cached_pending = {
                    let mut guard = st.pending_selection.lock_safe();
                    let prev = std::mem::replace(&mut *guard, PendingSelection::None);
                    match prev {
                        PendingSelection::Ready { text, at }
                            if pop_was_visible && at.elapsed() < Duration::from_secs(8) =>
                        {
                            Some(text)
                        }
                        _ => None,
                    }
                };

                let txt = if let Some(t) = cached_pending {
                    st.last_primary_text.lock_safe().clear();
                    t
                } else {
                    tokio::task::spawn_blocking(|| {
                        let ctx = sel_platform::capture_target_ctx(None);
                        sel_platform::read_selection_or_clipboard(Some(&ctx))
                    })
                    .await
                    .unwrap_or_default()
                };
                if txt.is_empty() {
                    show_managed_window(&app_c, "mini");
                } else {
                    let query = truncate_chars(&txt, MAX_SELECTION_CHARS);
                    query_in_mini(&app_c, &query);
                }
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
            let clicks = st
                .internal_clicks
                .try_lock()
                .map(|m| m.clone())
                .unwrap_or_default();

            for label in ["pop", "hover"] {
                let recent = clicks
                    .get(label)
                    .map(|t| now.duration_since(*t) < Duration::from_millis(220))
                    .unwrap_or(false);
                if !recent {
                    if let Some(w) = app_m.get_webview_window(label) {
                        if w.is_visible().unwrap_or(false) {
                            if label == "hover" {
                                st.hover_card_hovered.store(false, Ordering::SeqCst);
                                maybe_stop_tts(&st);
                            }
                            let _ = w.hide();
                        }
                    }
                }
            }

            let mini_recent = clicks
                .get("mini")
                .map(|t| now.duration_since(*t) < Duration::from_millis(260))
                .unwrap_or(false);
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

pub fn handle_dismiss(app_c: AppHandle) {
    let app_m = app_c.clone();
    let _ = app_c.run_on_main_thread(move || {
        app_m
            .state::<AppState>()
            .hover_card_hovered
            .store(false, Ordering::SeqCst);
        for label in ["pop", "hover"] {
            if let Some(w) = app_m.get_webview_window(label) {
                if w.is_visible().unwrap_or(false) {
                    let _ = w.hide();
                }
            }
        }
    });
}
