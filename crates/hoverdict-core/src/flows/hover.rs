use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::text::truncate_chars;
use crate::geometry::{monitor_scale_at, place_avoiding_cursor};
use crate::platform::cursor::{probe_exact_cursor, query_pointer_fast};
use crate::platform::hotkeys::pure_modifier_hotkey;
use crate::platform::ocr::{ocr_word_at_crop_cancellable, HoverOcrHints};
use crate::platform::selection;
use crate::platform::tts::speak_start;
use crate::state::MAX_SELECTION_CHARS;
use crate::ui_host::{AppContext, HoverStatePayload, WindowId};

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

fn spawn_hover_move_watcher(
    ctx: Arc<AppContext>,
    gen: u64,
    origin: (i32, i32),
    fallback_pos: (i32, i32),
) {
    crate::runtime::spawn(async move {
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
            if ctx.state.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
            if !ctx.ui.is_window_visible(WindowId::Hover) {
                return;
            }
            let card_rect = match ctx.ui.window_outer_rect(WindowId::Hover) {
                Some((wx, wy, ww, wh, _sf)) => (wx, wy, ww.max(120), wh.max(40)),
                None => (fallback_pos.0, fallback_pos.1, 320, 180),
            };
            let cur = {
                #[cfg(target_os = "linux")]
                {
                    if crate::platform::is_wayland() {
                        let (mx, my) = crate::platform::cursor::evdev_motion_snapshot();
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
            if ctx.state.hover.card_hovered.load(Ordering::SeqCst) {
                let far_away = cur
                    .map(|(cx, cy)| {
                        rect_distance(cx, cy, card_rect.0, card_rect.1, card_rect.2, card_rect.3)
                            > 36.0
                    })
                    .unwrap_or(false);
                if far_away {
                    stale_hover_ticks = stale_hover_ticks.saturating_add(1);
                    if stale_hover_ticks >= 2 {
                        ctx.state.hover.card_hovered.store(false, Ordering::SeqCst);
                        stale_hover_ticks = 0;
                    }
                } else {
                    stale_hover_ticks = 0;
                    min_dist = Some(0.0);
                    tokio::time::sleep(Duration::from_millis(100)).await;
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
                        min_dist = Some(dist_now);
                    } else if dist_now > origin_dist + 18.0 {
                        ctx.state.hover.seq.fetch_add(1, Ordering::SeqCst);
                        ctx.maybe_stop_tts();
                        ctx.ui.hide_window(WindowId::Hover);
                        return;
                    }
                }
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
}

pub fn handle_hover_trigger(ctx: Arc<AppContext>) {
    crate::runtime::spawn(async move {
        let st = &ctx.state;
        if st.snip.ocr_capturing.load(Ordering::SeqCst) {
            return;
        }
        let blacklist = st.config_snapshot().app_blacklist.clone();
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
            let cfg = st.config_snapshot();
            let sel_same_mod = cfg.selection_hotkey_enabled()
                && cfg
                    .hotkeys
                    .get("translate_selection")
                    .and_then(|s| pure_modifier_hotkey(s))
                    == Some(cfg.hover_lookup_modifier.as_str());
            (cfg.hover_lookup_modifier == "none", sel_same_mod)
        };

        if sel_takes_priority {
            let pending_txt = st
                .selection
                .take_pending_for_trigger(Duration::from_secs(15));
            let selected = if let Some((t, r)) = pending_txt {
                Some((t, r))
            } else {
                let raw = tokio::task::spawn_blocking(|| {
                    let tctx = selection::capture_target_ctx(None);
                    selection::read_passive(Some(&tctx))
                })
                .await
                .ok()
                .flatten()
                .filter(|t| !t.is_empty());

                #[cfg(target_os = "linux")]
                let raw = raw.and_then(|t| {
                    let norm = truncate_chars(&t, MAX_SELECTION_CHARS);
                    if st.selection.accept_if_changed(&norm, false) {
                        Some(norm)
                    } else {
                        None
                    }
                });

                raw.map(|t| (t, None))
            };
            if let Some((txt, sel_rect)) = selected {
                ctx.ui.hide_window(WindowId::Pop);
                let query = truncate_chars(&txt, MAX_SELECTION_CHARS);
                if st.config_snapshot().selection_overlay_replace {
                    crate::flows::show_selection_overlay(&ctx, query, sel_rect).await;
                } else {
                    ctx.query_in_mini(&query);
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
            if st.hover.card_hovered.load(Ordering::SeqCst) {
                return;
            }
            let over_own = [WindowId::Mini, WindowId::Settings].iter().any(|&id| {
                if !ctx.ui.is_window_visible(id) {
                    return false;
                }
                match ctx.ui.window_outer_rect(id) {
                    Some((wx, wy, ww, wh, _)) => x >= wx && x <= wx + ww && y >= wy && y <= wy + wh,
                    None => false,
                }
            });
            if over_own {
                return;
            }
        }

        if ctx.ui.is_window_visible(WindowId::Hover) {
            ctx.ui.hide_window(WindowId::Hover);
            tokio::time::sleep(Duration::from_millis(75)).await;
        }

        let gen = st.hover.seq.fetch_add(1, Ordering::SeqCst) + 1;
        if !is_none_mode {
            ctx.emit_hover_state(HoverStatePayload::Focusing);
        }

        let (hx, hy) = place_avoiding_cursor(ctx.ui.as_ref(), x, y, 320, 180, sw, sh);
        let dpi_scale = monitor_scale_at(ctx.ui.as_ref(), x, y) as f32;

        let (uia_res, is_desktop) = tokio::task::spawn_blocking(move || {
            (selection::read_hover_uia(x, y), selection::is_desktop_point(x, y))
        })
        .await
        .unwrap_or_default();
        if st.hover.seq.load(Ordering::SeqCst) != gen {
            return;
        }

        let used_uia_direct = uia_res.direct_word.is_some();
        let word_opt = if let Some(direct_word) = uia_res.direct_word {
            Some(direct_word)
        } else {
            if st.capturer.needs_wayland_auth() {
                ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                ctx.emit_hover_state(HoverStatePayload::NeedAuth {
                    title: None,
                    message: None,
                });
                return;
            }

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
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }

            if !is_none_mode {
                ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                ctx.emit_hover_state(HoverStatePayload::Focusing);
            }

            if crop_opt.is_none()
                && (st.capturer.needs_wayland_auth() || st.capturer.needs_monitor_reauth())
            {
                let is_multi = st.capturer.needs_monitor_reauth();
                ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                ctx.emit_hover_state(if is_multi {
                    HoverStatePayload::NeedAuth {
                        title: Some("当前屏幕未授权静默截屏".into()),
                        message: Some(
                            "请在系统弹窗中同时勾选所有显示器，授权一次后永久记住。".into(),
                        ),
                    }
                } else {
                    HoverStatePayload::NeedAuth {
                        title: None,
                        message: None,
                    }
                });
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
                    let st_ocr = Arc::clone(&ctx.state);
                    tokio::task::spawn_blocking(move || {
                        ocr_word_at_crop_cancellable(
                            &crop,
                            rx,
                            ry,
                            &hints,
                            Some((&st_ocr.hover.seq, gen)),
                        )
                    })
                    .await
                    .ok()
                    .flatten()
                }
                None => None,
            }
        };
        if st.hover.seq.load(Ordering::SeqCst) != gen {
            return;
        }

        let Some(word) = word_opt.filter(|w| !w.trim().is_empty()) else {
            crate::core::log::info("hover", &format!("miss at ({x},{y}) desktop={is_desktop}"));
            if !is_none_mode {
                ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                ctx.emit_hover_state(HoverStatePayload::Miss {
                    message: Some("未识别到单词".into()),
                });
            } else {
                ctx.ui.hide_window(WindowId::Hover);
            }
            return;
        };

        lookup_and_emit_hover(
            &ctx,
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

pub fn handle_hover_manual_lookup(ctx: Arc<AppContext>, raw_word: String) {
    let word = raw_word.trim().to_string();
    if word.is_empty() {
        return;
    }
    crate::runtime::spawn(async move {
        let gen = ctx.state.hover.seq.fetch_add(1, Ordering::SeqCst) + 1;
        lookup_and_emit_hover(&ctx, gen, word, None, None, false, false).await;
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
    ctx: &Arc<AppContext>,
    gen: u64,
    mut word: String,
    origin_pos: Option<(i32, i32)>,
    popup_pos: Option<(i32, i32)>,
    show_now: bool,
    allow_spell_retry: bool,
) {
    let st = &ctx.state;
    let cfg = st.config_snapshot();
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
            ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
        }
    }
    if cached_opt.is_none() {
        ctx.emit_hover_state(HoverStatePayload::Loading { word: word.clone() });
    }

    let query_word_with_fallback = |q: String, tgt: String| {
        let eng = st.engine.clone();
        let cfg_c = cfg.clone();
        let svc_c = svc_id.clone();
        let st_c = Arc::clone(&ctx.state);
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

            if (res.error.is_some() || (res.translated_text.is_empty() && res.parts.is_empty()))
                && st_c.hover.seq.load(Ordering::SeqCst) == gen
            {
                let fallback_id = cfg_c
                    .service_order
                    .iter()
                    .find(|id| {
                        **id != svc_c
                            && cfg_c.services.get(*id).map(|s| s.enabled).unwrap_or(false)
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

    if st.hover.seq.load(Ordering::SeqCst) != gen {
        return;
    }

    let mut corrected_from: Option<String> = None;
    if allow_spell_retry
        && cfg.hover_spell_suggest
        && detected == "en"
        && hover_result_lacks_meaning(&word, &res)
    {
        if let Some(sug) =
            crate::services::spell::fetch_spell_suggestion(&st.engine.http_client(), &word).await
        {
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
            let sug_res = query_word_with_fallback(sug.clone(), target.clone()).await;
            if st.hover.seq.load(Ordering::SeqCst) != gen {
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
    ctx.emit_hover_state(HoverStatePayload::Result {
        word,
        corrected_from,
        result: Box::new(res),
    });
    if cfg.hover_hide_on_move {
        if let (Some(orig), Some(pop)) = (origin_pos, popup_pos) {
            spawn_hover_move_watcher(Arc::clone(ctx), gen, orig, pop);
        }
    }
}
