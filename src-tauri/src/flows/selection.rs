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
pub fn handle_selection_gesture(
    app_c: AppHandle,
    is_multi_click: bool,
    #[allow(unused_variables)] started_on_text: bool,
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
        if st.ocr_capturing.load(Ordering::SeqCst) {
            return;
        }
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

            let prev_text = st.last_primary_text.lock_safe().clone();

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
            {
                let mut prev = st.last_primary_text.lock_safe();
                if *prev == text {
                    return;
                }
                *prev = text.clone();
            }
            *st.pending_selection.lock_safe() = PendingSelection::Ready {
                text,
                at: Instant::now(),
            };
            if st.config.lock_safe().selection_popup_enabled() {
                if let Ok(Some((x, y, sw, sh))) = pos_res {
                    let (px, py) = clamp_pos_for_app(&app_c, x + 4, y + 6, 36, 36, sw, sh);
                    show_popup_at(&app_c, "pop", px, py);
                    let _ = app_c.emit_to("pop", "pop-show", ());
                }
            }
        }

        #[cfg(not(target_os = "linux"))]
        {
            let delay = if is_multi_click { 40 } else { 38 };
            tokio::time::sleep(Duration::from_millis(delay)).await;

            if st.ocr_capturing.load(Ordering::SeqCst) {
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
                    let mut prev = st.last_primary_text.lock_safe();
                    if *prev == text && !started_on_text && (is_multi_click || !likely_text) {
                        return;
                    }
                    *prev = text.clone();
                    drop(prev);
                    *st.pending_selection.lock_safe() = PendingSelection::Ready {
                        text,
                        at: Instant::now(),
                    };
                }
                selection::PassiveSelection::Empty => {
                    st.last_primary_text.lock_safe().clear();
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
                            *st.last_primary_text.lock_safe() = text.clone();
                            *st.pending_selection.lock_safe() = PendingSelection::Ready {
                                text,
                                at: Instant::now(),
                            };
                        } else {
                            st.last_primary_text.lock_safe().clear();
                            return;
                        }
                    } else {
                        return;
                    }
                }
            }

            if st.config.lock_safe().selection_popup_enabled() {
                let (px, py) = clamp_pos_for_app(&app_c, x + 4, y + 6, 36, 36, sw, sh);
                show_popup_at(&app_c, "pop", px, py);
                let _ = app_c.emit_to("pop", "pop-show", ());
            }
        }
    });
}

