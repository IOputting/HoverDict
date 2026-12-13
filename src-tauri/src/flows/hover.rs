use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::truncate_chars;
use crate::platform::cursor::{probe_exact_cursor, query_pointer_fast};
use crate::platform::hotkeys::pure_modifier_hotkey;
use crate::platform::ocr::{ocr_word_at_crop_cancellable, HoverOcrHints};
use crate::platform::selection;
use crate::platform::tts::speak_start;
use crate::state::{AppState, PendingSelection, MAX_SELECTION_CHARS};
use crate::window::{
    maybe_stop_tts, monitor_scale_at, place_avoiding_cursor, query_in_mini, show_popup_at,
};

/// Euclidean distance from point `(px, py)` to rectangle `[rx, ry, rx+rw, ry+rh]` (`0.0` if inside).
fn rect_distance(px: i32, py: i32, rx: i32, ry: i32, rw: i32, rh: i32) -> f64 {
    let dx = if px < rx {
        (rx - px) as f64
    } else if px > rx + rw {
        (px - (rx + rw)) as f64
    } else {
        0.0
    };
    let dy = if py < ry {
        (ry - py) as f64
    } else if py > ry + rh {
        (py - (ry + rh)) as f64
    } else {
        0.0
    };
    (dx * dx + dy * dy).sqrt()
}

/// Watch cursor movement after a hover result card is shown and hide immediately when
/// the user moves away from the card (while keeping it visible when moving toward the card).
fn spawn_hover_move_watcher(
    app: AppHandle,
    gen: u64,
    origin: (i32, i32),
    fallback_pos: (i32, i32),
) {
    tauri::async_runtime::spawn(async move {
        // Brief grace period so initial card placement settles.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let mut min_dist: Option<f64> = None;
        let mut stale_hover_ticks: u8 = 0;
        #[cfg(target_os = "linux")]
        let (base_mx, base_my) = crate::platform::cursor::evdev_motion_snapshot();
        #[cfg(target_os = "linux")]
        let init_x11 = tokio::task::spawn_blocking(query_pointer_fast)
            .await
            .ok()
            .flatten();

        loop {
            let st = app.state::<AppState>();
            if st.hover_seq.load(Ordering::SeqCst) != gen {
                return;
            }
            let card_rect = {
                let Some(hw) = app.get_webview_window("hover") else {
                    return;
                };
                if !hw.is_visible().unwrap_or(false) {
                    return;
                }
                match (hw.outer_position(), hw.outer_size()) {
                    (Ok(pos), Ok(sz)) => {
                        #[cfg(target_os = "macos")]
                        let sf = hw.scale_factor().unwrap_or(1.0).max(0.5);
                        #[cfg(not(target_os = "macos"))]
                        let sf = 1.0f64;
                        (
                            (pos.x as f64 / sf).round() as i32,
                            (pos.y as f64 / sf).round() as i32,
                            ((sz.width as f64 / sf).round() as i32).max(120),
                            ((sz.height as f64 / sf).round() as i32).max(40),
                        )
                    }
                    _ => (fallback_pos.0, fallback_pos.1, 320, 180),
                }
            };
            let cur = {
                #[cfg(target_os = "linux")]
                {
                    if crate::platform::is_wayland() {
                        let (mx, my) = crate::platform::cursor::evdev_motion_snapshot();
                        // Scale down raw evdev hardware counts (mickeys) so high-DPI mice
                        // do not trigger premature dismissal on tiny hand jitter.
                        let dx = ((mx - base_mx) / 3) as i32;
                        let dy = ((my - base_my) / 3) as i32;
                        let x11_cur = tokio::task::spawn_blocking(query_pointer_fast)
                            .await
                            .ok()
                            .flatten();
                        if dx != 0 || dy != 0 {
                            Some((origin.0 + dx, origin.1 + dy))
                        } else if x11_cur != init_x11 {
                            x11_cur
                        } else {
                            Some(origin)
                        }
                    } else {
                        tokio::task::spawn_blocking(query_pointer_fast)
                            .await
                            .ok()
                            .flatten()
                    }
                }
                #[cfg(not(target_os = "linux"))]
                {
                    tokio::task::spawn_blocking(query_pointer_fast)
                        .await
                        .ok()
                        .flatten()
                }
            };
            if st.hover_card_hovered.load(Ordering::SeqCst) {
                let far_away = cur
                    .map(|(cx, cy)| {
                        rect_distance(cx, cy, card_rect.0, card_rect.1, card_rect.2, card_rect.3)
                            > 36.0
                    })
                    .unwrap_or(false);
                if far_away {
                    stale_hover_ticks = stale_hover_ticks.saturating_add(1);
                    if stale_hover_ticks >= 2 {
                        // Recover from missed webview mouseleave event
                        st.hover_card_hovered.store(false, Ordering::SeqCst);
                        stale_hover_ticks = 0;
                    }
                } else {
                    stale_hover_ticks = 0;
                    min_dist = Some(0.0);
                    tokio::time::sleep(Duration::from_millis(45)).await;
                    continue;
                }
            }
            if let Some((cx, cy)) = cur {
                let dist_now =
                    rect_distance(cx, cy, card_rect.0, card_rect.1, card_rect.2, card_rect.3);
                let origin_dist = *min_dist.get_or_insert_with(|| {
                    rect_distance(
                        origin.0,
                        origin.1,
                        card_rect.0,
                        card_rect.1,
                        card_rect.2,
                        card_rect.3,
                    )
                });
                let moved =
                    (((cx - origin.0) as f64).powi(2) + ((cy - origin.1) as f64).powi(2)).sqrt();

                if dist_now <= 12.0 {
                    min_dist = Some(0.0);
                } else if moved > 10.0 {
                    if dist_now < origin_dist {
                        // Moving toward the hover card: update closest approach and keep open.
                        min_dist = Some(dist_now);
                    } else if dist_now > origin_dist + 18.0 {
                        // Moved away from the hover card: hide immediately.
                        st.hover_seq.fetch_add(1, Ordering::SeqCst);
                        maybe_stop_tts(&st);
                        let app_h = app.clone();
                        let _ = app.run_on_main_thread(move || {
                            if let Some(w) = app_h.get_webview_window("hover") {
                                let _ = w.hide();
                            }
                        });
                        return;
                    }
                }
            }

            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    });
}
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
                #[cfg(not(target_os = "linux"))]
                st.last_primary_text.lock_safe().clear();
                #[cfg(target_os = "linux")]
                {
                    *st.last_primary_text.lock_safe() = t.clone();
                }
                Some((t, r))
            } else {
                let raw = tokio::task::spawn_blocking(|| {
                    let ctx = selection::capture_target_ctx(None);
                    selection::read_passive(Some(&ctx))
                })
                .await
                .ok()
                .flatten()
                .filter(|t| !t.is_empty());

                // On Linux (Wayland/X11), PRIMARY selection persists indefinitely even after
                // deselecting or switching windows. Only treat it as a fresh selection during
                // hover when it actually changed from `last_primary_text` (e.g. keyboard Shift+Arrow);
                // otherwise proceed with normal hover OCR instead of popping up a phantom overlay!
                #[cfg(target_os = "linux")]
                let raw = raw.and_then(|t| {
                    let norm = truncate_chars(&t, MAX_SELECTION_CHARS);
                    let mut prev = st.last_primary_text.lock_safe();
                    if *prev == norm {
                        None
                    } else {
                        *prev = norm.clone();
                        Some(norm)
                    }
                });

                raw.map(|t| (t, None))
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

        let (hx, hy) = place_avoiding_cursor(&app_c, x, y, 320, 180, sw, sh);
        let dpi_scale = monitor_scale_at(&app_c, x, y) as f32;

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

            // Scale the capture box on physical-coordinate platforms (Windows/Linux)
            // so 200% 4K monitors still capture the same logical reading area (~480x160pt).
            let cap_scale = if cfg!(target_os = "macos") {
                1.0f32
            } else {
                dpi_scale.clamp(1.0, 3.0)
            };
            let cap_w = (480.0 * cap_scale).round() as i32;
            let cap_h = (160.0 * cap_scale).round() as i32;
            let cap_ox = (240.0 * cap_scale).round() as i32;
            let cap_oy = (65.0 * cap_scale).round() as i32;
            let crop_opt = st
                .capturer
                .capture_region(x - cap_ox, y - cap_oy, cap_w, cap_h, sw, sh)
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
                dpi_scale,
            };
            match crop_opt {
                Some((crop, ax, ay, sx, sy)) => {
                    let rx = ((x - ax) as f32 * sx).round() as i32;
                    let ry = ((y - ay) as f32 * sy).round() as i32;
                    let app_ocr = app_c.clone();
                    tokio::task::spawn_blocking(move || {
                        let st_ocr = app_ocr.state::<AppState>();
                        ocr_word_at_crop_cancellable(
                            &crop,
                            rx,
                            ry,
                            &hints,
                            Some((&st_ocr.hover_seq, gen)),
                        )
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

        lookup_and_emit_hover(
            &app_c,
            gen,
            word,
            Some((x, y)),
            Some((hx, hy)),
            is_none_mode || used_uia_direct,
            true,
        )
        .await;
    });
}

/// Re-query a manually edited word directly inside the visible hover card.
pub fn handle_hover_manual_lookup(app_c: AppHandle, raw_word: String) {
    let word = raw_word.trim().to_string();
    if word.is_empty() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let st = app_c.state::<AppState>();
        let gen = st.hover_seq.fetch_add(1, Ordering::SeqCst) + 1;
        lookup_and_emit_hover(&app_c, gen, word, None, None, false, false).await;
    });
}

fn hover_result_lacks_meaning(word: &str, res: &crate::services::TranslationResult) -> bool {
    if res.error.is_some() {
        return true;
    }
    if res.parts.is_empty() && res.translated_text.trim().is_empty() {
        return true;
    }
    res.parts.is_empty() && res.translated_text.trim().eq_ignore_ascii_case(word.trim())
}

async fn lookup_and_emit_hover(
    app_c: &AppHandle,
    gen: u64,
    mut word: String,
    origin_pos: Option<(i32, i32)>,
    popup_pos: Option<(i32, i32)>,
    show_now: bool,
    allow_spell_retry: bool,
) {
    let st = app_c.state::<AppState>();
    let cfg = st.config.lock_safe().clone();
    let detected = detect_language(&word);
    let target = resolve_target_language(detected, "auto");
    let svc_id = if cfg.hover_service != "auto" && cfg.services.contains_key(&cfg.hover_service) {
        cfg.hover_service.clone()
    } else {
        cfg.service_order
            .iter()
            .find(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
            .cloned()
            .unwrap_or_else(|| "youdao".into())
    };

    let cached_opt = if cfg.keep_hover_cache {
        crate::core::cache::get_hover_word_cache(&svc_id, &target, &word).map(|mut c| {
            c.query_id = gen;
            c
        })
    } else {
        None
    };

    if show_now {
        if let Some((hx, hy)) = popup_pos {
            show_popup_at(app_c, "hover", hx, hy);
        }
    }
    if cached_opt.is_none() {
        let _ = app_c.emit_to(
            "hover",
            "hover-state",
            serde_json::json!({"state": "loading", "word": word}),
        );
    }

    let query_word_with_fallback = |q: String, tgt: String| {
        let eng = st.engine.clone();
        let cfg_c = cfg.clone();
        let svc_c = svc_id.clone();
        let app_h = app_c.clone();
        async move {
            let mut res = match tokio::time::timeout(
                Duration::from_millis(4500),
                eng.translate_one(gen, &svc_c, &cfg_c, &q, "auto", &tgt, false, |_| {}),
            )
            .await
            {
                Ok(r) => r,
                Err(_) => {
                    let mut r = crate::services::empty_result(&svc_c, &q, &tgt);
                    r.query_id = gen;
                    r.error = Some("查询超时，请重试".into());
                    r
                }
            };

            let st_now = app_h.state::<AppState>();
            if (res.error.is_some() || (res.translated_text.is_empty() && res.parts.is_empty()))
                && st_now.hover_seq.load(Ordering::SeqCst) == gen
            {
                let fallback_id = cfg_c
                    .service_order
                    .iter()
                    .find(|id| {
                        **id != svc_c && cfg_c.services.get(*id).map(|s| s.enabled).unwrap_or(false)
                    })
                    .cloned()
                    .or_else(|| {
                        if svc_c == "youdao" {
                            Some("bing_dict".into())
                        } else {
                            Some("youdao".into())
                        }
                    });
                if let Some(fb_id) = fallback_id {
                    if let Ok(fb_res) = tokio::time::timeout(
                        Duration::from_secs(6),
                        eng.translate_one(gen, &fb_id, &cfg_c, &q, "auto", &tgt, false, |_| {}),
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
            res
        }
    };

    let mut res = match cached_opt {
        Some(cached) => cached,
        None => query_word_with_fallback(word.clone(), target.clone()).await,
    };

    if st.hover_seq.load(Ordering::SeqCst) != gen {
        return;
    }

    // Experimental: if enabled and hover OCR produced an English word with no meaningful
    // dictionary hit, concurrently query Youdao + Datamuse + Bing Autosuggest and retry once.
    let mut corrected_from: Option<String> = None;
    if allow_spell_retry
        && cfg.hover_spell_suggest
        && detected == "en"
        && hover_result_lacks_meaning(&word, &res)
    {
        if let Some(sug) =
            crate::services::spell::fetch_spell_suggestion(&st.engine.http_client(), &word).await
        {
            if st.hover_seq.load(Ordering::SeqCst) != gen {
                return;
            }
            let sug_res = query_word_with_fallback(sug.clone(), target.clone()).await;
            if st.hover_seq.load(Ordering::SeqCst) != gen {
                return;
            }
            if !hover_result_lacks_meaning(&sug, &sug_res) {
                corrected_from = Some(word);
                word = sug;
                res = sug_res;
            }
        }
    }

    if cfg.keep_hover_cache
        && res.error.is_none()
        && (!res.translated_text.is_empty() || !res.parts.is_empty())
    {
        let svc_save = svc_id.clone();
        let tgt_save = target.clone();
        let word_save = word.clone();
        let res_save = res.clone();
        drop(tokio::task::spawn_blocking(move || {
            crate::core::cache::put_hover_word_cache(&svc_save, &tgt_save, &word_save, &res_save);
        }));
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
        serde_json::json!({
            "state": "result",
            "word": word,
            "corrected_from": corrected_from,
            "result": res,
        }),
    );
    if cfg.hover_hide_on_move {
        if let (Some(orig), Some(pop)) = (origin_pos, popup_pos) {
            spawn_hover_move_watcher(app_c.clone(), gen, orig, pop);
        }
    }
}

