use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::truncate_chars;
use crate::platform::cursor::probe_exact_cursor;
use crate::platform::hotkeys::pure_modifier_hotkey;
use crate::platform::ocr::{ocr_word_at_crop_with_hints, HoverOcrHints};
use crate::platform::selection;
use crate::platform::tts::speak_start;
use crate::state::{AppState, PendingSelection, MAX_SELECTION_CHARS};
use crate::window::{clamp_pos_for_app, query_in_mini, show_popup_at};
pub fn handle_hover_trigger(app_c: AppHandle) {
    tauri::async_runtime::spawn(async move {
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
        let (is_none_mode, sel_takes_priority) = {
            let cfg = st.config.lock_safe();
            let sel_same_mod = cfg.selection_hotkey_enabled()
                && cfg
                    .hotkeys
                    .get("translate_selection")
                    .and_then(|s| pure_modifier_hotkey(s))
                    == Some(cfg.hover_lookup_modifier.as_str());
            (cfg.hover_lookup_modifier == "none", sel_same_mod)
        };

        // When the selection-translation hotkey is the same single modifier as hover lookup
        // (e.g. both are Ctrl), active text selection takes priority over hover OCR.
        if sel_takes_priority {
            let pending_txt = {
                let mut guard = st.pending_selection.lock_safe();
                match &*guard {
                    PendingSelection::Ready { text, at, rect }
                        if at.elapsed() < Duration::from_secs(15) && !text.is_empty() =>
                    {
                        let t = text.clone();
                        let r = *rect;
                        *guard = PendingSelection::None;
                        Some((t, r))
                    }
                    _ => None,
                }
            };
            let selected = if let Some((t, r)) = pending_txt {
                st.last_primary_text.lock_safe().clear();
                Some((t, r))
            } else {
                tokio::task::spawn_blocking(|| {
                    let ctx = selection::capture_target_ctx(None);
                    selection::read_passive(Some(&ctx))
                })
                .await
                .ok()
                .flatten()
                .filter(|t| !t.is_empty())
                .map(|t| (t, None))
            };
            if let Some((txt, sel_rect)) = selected {
                let app_pop = app_c.clone();
                let _ = app_c.run_on_main_thread(move || {
                    if let Some(w) = app_pop.get_webview_window("pop") {
                        let _ = w.hide();
                    }
                });
                let query = truncate_chars(&txt, MAX_SELECTION_CHARS);
                if st.config.lock_safe().selection_overlay_replace {
                    crate::flows::show_selection_overlay(&app_c, query, sel_rect).await;
                } else {
                    query_in_mini(&app_c, &query);
                }
                return;
            }
        }

        let Some((x, y, sw, sh)) = tokio::task::spawn_blocking(probe_exact_cursor)
            .await
            .ok()
            .flatten()
        else {
            return;
        };

        if is_none_mode {
            if st.hover_card_hovered.load(Ordering::SeqCst) {
                return;
            }
            let over_own = ["mini", "settings"].iter().any(|lbl| {
                app_c
                    .get_webview_window(lbl)
                    .map(|w| {
                        if !w.is_visible().unwrap_or(false) {
                            return false;
                        }
                        match (w.outer_position(), w.outer_size()) {
                            (Ok(pos), Ok(sz)) => {
                                #[cfg(target_os = "macos")]
                                let sf = w.scale_factor().unwrap_or(1.0).max(0.5);
                                #[cfg(not(target_os = "macos"))]
                                let sf = 1.0f64;
                                let wx = (pos.x as f64 / sf).round() as i32;
                                let wy = (pos.y as f64 / sf).round() as i32;
                                let ww = (sz.width as f64 / sf).round() as i32;
                                let wh = (sz.height as f64 / sf).round() as i32;
                                x >= wx && x <= wx + ww && y >= wy && y <= wy + wh
                            }
                            _ => false,
                        }
                    })
                    .unwrap_or(false)
            });
            if over_own {
                return;
            }
        }

        {
            let (tx_vis, rx_vis) = tokio::sync::oneshot::channel::<bool>();
            let app_hide = app_c.clone();
            let _ = app_c.run_on_main_thread(move || {
                let mut vis = false;
                if let Some(hw) = app_hide.get_webview_window("hover") {
                    if hw.is_visible().unwrap_or(false) {
                        vis = true;
                        let _ = hw.hide();
                    }
                }
                let _ = tx_vis.send(vis);
            });
            if rx_vis.await.unwrap_or(false) {
                tokio::time::sleep(Duration::from_millis(75)).await;
            }
        }

        let gen = st.hover_seq.fetch_add(1, Ordering::SeqCst) + 1;
        if !is_none_mode {
            let _ = app_c.emit_to("hover", "hover-state", serde_json::json!({"state": "focusing"}));
        }

        let (hx, hy) = clamp_pos_for_app(&app_c, x + 12, y + 18, 320, 180, sw, sh);

        let (uia_res, is_desktop) = tokio::task::spawn_blocking(move || {
            (selection::read_hover_uia(x, y), selection::is_desktop_point(x, y))
        })
        .await
        .unwrap_or_default();
        if st.hover_seq.load(Ordering::SeqCst) != gen {
            return;
        }

        let used_uia_direct = uia_res.direct_word.is_some();
        let word_opt = if let Some(direct_word) = uia_res.direct_word {
            Some(direct_word)
        } else {
            if st.capturer.needs_wayland_auth() {
                show_popup_at(&app_c, "hover", hx, hy);
                let _ = app_c.emit_to(
                    "hover",
                    "hover-state",
                    serde_json::json!({"state": "need_auth"}),
                );
                return;
            }

            let crop_opt = st
                .capturer
                .capture_region(x - 210, y - 60, 420, 150, sw, sh)
                .await;
            if st.hover_seq.load(Ordering::SeqCst) != gen {
                return;
            }

            if !is_none_mode {
                show_popup_at(&app_c, "hover", hx, hy);
                let _ = app_c.emit_to(
                    "hover",
                    "hover-state",
                    serde_json::json!({"state": "focusing"}),
                );
            }

            if crop_opt.is_none()
                && (st.capturer.needs_wayland_auth() || st.capturer.needs_monitor_reauth())
            {
                let is_multi = st.capturer.needs_monitor_reauth();
                if let Ok(mut c) = st.config.lock() {
                    c.screencast_restore_token.clear();
                    let _ = c.save();
                }
                show_popup_at(&app_c, "hover", hx, hy);
                let _ = app_c.emit_to(
                    "hover",
                    "hover-state",
                    if is_multi {
                        serde_json::json!({
                            "state": "need_auth",
                            "title": "当前屏幕未授权静默截屏",
                            "message": "请在系统弹窗中同时勾选所有显示器，授权一次后永久记住。"
                        })
                    } else {
                        serde_json::json!({"state": "need_auth"})
                    },
                );
                return;
            }

            let hints = HoverOcrHints {
                is_desktop,
                uia_words: uia_res.context_words,
            };
            match crop_opt {
                Some((crop, ax, ay, sx, sy)) => {
                    let rx = ((x - ax) as f32 * sx).round() as i32;
                    let ry = ((y - ay) as f32 * sy).round() as i32;
                    tokio::task::spawn_blocking(move || {
                        ocr_word_at_crop_with_hints(&crop, rx, ry, &hints)
                    })
                    .await
                    .ok()
                    .flatten()
                }
                None => None,
            }
        };
        if st.hover_seq.load(Ordering::SeqCst) != gen {
            return;
        }

        let Some(word) = word_opt.filter(|w| !w.trim().is_empty()) else {
            crate::core::log::info("hover", &format!("miss at ({x},{y}) desktop={is_desktop}"));
            if !is_none_mode {
                show_popup_at(&app_c, "hover", hx, hy);
                let _ = app_c.emit_to(
                    "hover",
                    "hover-state",
                    serde_json::json!({"state": "miss", "message": "未识别到单词"}),
                );
            } else {
                let app_h = app_c.clone();
                let _ = app_c.run_on_main_thread(move || {
                    if let Some(hw) = app_h.get_webview_window("hover") {
                        let _ = hw.hide();
                    }
                });
            }
            return;
        };

        if is_none_mode || used_uia_direct {
            show_popup_at(&app_c, "hover", hx, hy);
        }
        let _ = app_c.emit_to(
            "hover",
            "hover-state",
            serde_json::json!({"state": "loading", "word": word}),
        );

        let cfg = st.config.lock_safe().clone();
        let detected = detect_language(&word);
        let target = resolve_target_language(detected, "auto");
        let svc_id = if cfg.hover_service != "auto" && cfg.services.contains_key(&cfg.hover_service)
        {
            cfg.hover_service.clone()
        } else {
            cfg.service_order
                .iter()
                .find(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
                .cloned()
                .unwrap_or_else(|| "youdao".into())
        };

        let mut res = if cfg.keep_hover_cache {
            if let Some(mut cached) =
                crate::core::cache::get_hover_word_cache(&svc_id, &target, &word)
            {
                cached.query_id = gen;
                cached
            } else {
                match tokio::time::timeout(
                    Duration::from_millis(4500),
                    st.engine
                        .translate_one(gen, &svc_id, &cfg, &word, "auto", &target, false, |_| {}),
                )
                .await
                {
                    Ok(r) => r,
                    Err(_) => {
                        let mut r = crate::services::empty_result(&svc_id, &word, &target);
                        r.query_id = gen;
                        r.error = Some("查询超时，请重试".into());
                        r
                    }
                }
            }
        } else {
            match tokio::time::timeout(
                Duration::from_millis(4500),
                st.engine
                    .translate_one(gen, &svc_id, &cfg, &word, "auto", &target, false, |_| {}),
            )
            .await
            {
                Ok(r) => r,
                Err(_) => {
                    let mut r = crate::services::empty_result(&svc_id, &word, &target);
                    r.query_id = gen;
                    r.error = Some("查询超时，请重试".into());
                    r
                }
            }
        };

        if (res.error.is_some() || (res.translated_text.is_empty() && res.parts.is_empty()))
            && st.hover_seq.load(Ordering::SeqCst) == gen
        {
            let fallback_id = cfg
                .service_order
                .iter()
                .find(|id| {
                    **id != svc_id && cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false)
                })
                .cloned()
                .or_else(|| {
                    if svc_id == "youdao" {
                        Some("bing_dict".into())
                    } else {
                        Some("youdao".into())
                    }
                });
            if let Some(fb_id) = fallback_id {
                if let Ok(fb_res) = tokio::time::timeout(
                    Duration::from_secs(6),
                    st.engine
                        .translate_one(gen, &fb_id, &cfg, &word, "auto", &target, false, |_| {}),
                )
                .await
                {
                    if fb_res.error.is_none()
                        && (!fb_res.translated_text.is_empty() || !fb_res.parts.is_empty())
                    {
                        res = fb_res;
                    }
                }
            }
        }
        if st.hover_seq.load(Ordering::SeqCst) != gen {
            return;
        }
        if cfg.keep_hover_cache
            && res.error.is_none()
            && (!res.translated_text.is_empty() || !res.parts.is_empty())
        {
            let svc_save = svc_id.clone();
            let tgt_save = target.clone();
            let word_save = word.clone();
            let res_save = res.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::core::cache::put_hover_word_cache(&svc_save, &tgt_save, &word_save, &res_save);
            });
        }
        if cfg.hover_auto_speak {
            let audio_url = res
                .phonetics
                .iter()
                .find(|p| !p.audio_url.is_empty())
                .map(|p| p.audio_url.clone());
            speak_start(
                st.engine.http_client(),
                word.clone(),
                detected.to_string(),
                audio_url,
            );
        }
        let _ = app_c.emit_to(
            "hover",
            "hover-state",
            serde_json::json!({"state": "result", "word": word, "result": res}),
        );
    });
}

