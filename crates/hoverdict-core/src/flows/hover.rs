use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::truncate_chars;
use crate::geometry::{monitor_scale_at, place_avoiding_cursor};
use crate::platform::cursor::{probe_exact_cursor, query_pointer_fast};
use crate::platform::hotkeys::{notify_listener_config_changed, pure_modifier_hotkey};
use crate::platform::ocr::{ocr_word_at_crop_cancellable, HoverOcrHints};
use crate::platform::selection;
use crate::platform::tts::speak_start;
#[cfg(target_os = "linux")]
use crate::state::MAX_RAW_SELECTION_CHARS;
use crate::ui_host::{AppContext, HoverStatePayload, UiEvent, WindowId};

/// Short cooldown tracker for hover lookup services that fail/timeout repeatedly.
/// When `hover_service == "auto"`, a service in cooldown (2+ consecutive failures within 30s)
/// is temporarily demoted behind a healthy fallback so hover doesn't stall on every word.
static HOVER_FAIL_STATE: OnceLock<Mutex<HashMap<String, (u32, Instant)>>> = OnceLock::new();
static HOVER_OCR_SEM: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
static HOVER_OCR_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();
const HOVER_COOLDOWN_SECS: u64 = 30;

fn hover_ocr_semaphore() -> Arc<tokio::sync::Semaphore> {
    Arc::clone(HOVER_OCR_SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(1))))
}

fn hover_ocr_notify() -> &'static tokio::sync::Notify {
    HOVER_OCR_NOTIFY.get_or_init(tokio::sync::Notify::new)
}

fn hover_fail_map() -> &'static Mutex<HashMap<String, (u32, Instant)>> {
    HOVER_FAIL_STATE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_hover_service_in_cooldown(service_id: &str) -> bool {
    hover_fail_map()
        .lock_safe()
        .get(service_id)
        .map(|&(fails, at)| fails >= 2 && at.elapsed() < Duration::from_secs(HOVER_COOLDOWN_SECS))
        .unwrap_or(false)
}

fn record_hover_service_ok(service_id: &str) {
    hover_fail_map().lock_safe().remove(service_id);
}

fn record_hover_service_fail(service_id: &str) {
    let mut g = hover_fail_map().lock_safe();
    let entry = g
        .entry(service_id.to_string())
        .or_insert((0, Instant::now()));
    if entry.1.elapsed() >= Duration::from_secs(HOVER_COOLDOWN_SECS) {
        entry.0 = 1;
    } else {
        entry.0 = entry.0.saturating_add(1).min(8);
    }
    entry.1 = Instant::now();
}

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
                #[cfg(target_os = "windows")]
                {
                    query_pointer_fast()
                }
                #[cfg(not(any(target_os = "linux", target_os = "windows")))]
                {
                    tokio::task::spawn_blocking(query_pointer_fast)
                        .await
                        .ok()
                        .flatten()
                }
            };
            if ctx.state.hover.editing.load(Ordering::SeqCst) {
                stale_hover_ticks = 0;
                min_dist = Some(0.0);
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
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

fn shared_modifier(cfg: &crate::core::config::AppConfig) -> bool {
    cfg.selection_hotkey_enabled()
        && cfg.hotkeys.get("translate_selection").and_then(|s| pure_modifier_hotkey(s))
            == Some(cfg.hover_lookup_modifier.as_str())
}

pub fn handle_hover_trigger(ctx: Arc<AppContext>) {
    if ctx.state.snip.ocr_capturing.load(Ordering::SeqCst) {
        return;
    }
    let cfg_entry = ctx.state.config_snapshot();
    if cfg_entry.hover_lookup_modifier == "none"
        && ctx.state.hover.card_hovered.load(Ordering::SeqCst)
    {
        return;
    }
    // Allocate sequence synchronously at trigger entry so an Esc dismiss or newer trigger
    // during any subsequent async wait immediately invalidates this hover flow.
    #[cfg(target_os = "macos")]
    let origin = crate::platform::apple::pid();
    #[cfg(target_os = "macos")]
    let started = Instant::now();
    let gen = ctx.state.hover.seq.fetch_add(1, Ordering::SeqCst) + 1;
    // Immediately wake any older hover trigger waiting for the OCR permit so it drops without
    // allocating a screenshot or occupying the queue.
    hover_ocr_notify().notify_waiters();

    crate::runtime::spawn(async move {
        let _task_guard = ctx.state.begin_task();
        let st = &ctx.state;
        if st.snip.ocr_capturing.load(Ordering::SeqCst)
            || st.hover.seq.load(Ordering::SeqCst) != gen
        {
            return;
        }
        let blacklist = st.config_snapshot().app_blacklist.clone();
        if !blacklist.is_empty() {
            let blocked = tokio::task::spawn_blocking(move || {
                crate::platform::is_app_blacklisted(&blacklist)
            })
            .await
            .unwrap_or(cfg!(target_os = "macos"));
            if blocked || st.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
        }
        let (is_none_mode, sel_takes_priority) = {
            let cfg = st.config_snapshot();
            (cfg.hover_lookup_modifier == "none", shared_modifier(&cfg))
        };

        if sel_takes_priority {
            // Drag/double-click probes can still be waiting for accessibility
            // or clipboard restoration. Do not race them with a hover capture.
            let gesture = st.selection.current_gesture_id();
            if !st.selection.wait_for_probe(Duration::from_secs(2)).await
                || st.hover.seq.load(Ordering::SeqCst) != gen
                || st.selection.current_gesture_id() != gesture
            {
                return;
            }
            #[cfg(target_os = "macos")]
            if origin == 0 || crate::platform::apple::pid() != origin { return; }
            #[cfg(target_os = "linux")]
            let origin_window = tokio::task::spawn_blocking(selection::foreground_id)
                .await
                .ok()
                .flatten();
            #[cfg(target_os = "linux")]
            let _ = st.selection.prepare_shortcut(gesture, origin_window);
            #[cfg(target_os = "macos")]
            let pending_txt = None;
            #[cfg(not(target_os = "macos"))]
            let pending_txt = st
                .selection
                .take_permitted(Duration::from_secs(15), &st.config_snapshot().app_blacklist);
            let selected = if let Some((t, r)) = pending_txt {
                Some((t, r))
            } else {
                let raw = tokio::task::spawn_blocking(move || {
                    let tctx = selection::capture_target_ctx(None);
                    #[cfg(target_os = "macos")]
                    if tctx.pid != origin { return None; }
                    #[cfg(target_os = "macos")]
                    {
                        let (text, rect) = selection::read_for_trigger(Some(&tctx), false);
                        (!text.is_empty()).then_some((text, rect))
                    }
                    #[cfg(not(target_os = "macos"))]
                    selection::read_passive(Some(&tctx)).filter(|t| !t.is_empty())
                })
                .await
                .ok()
                .flatten();

                #[cfg(target_os = "linux")]
                let raw = raw.and_then(|t| {
                    let norm = truncate_chars(&t, MAX_RAW_SELECTION_CHARS);
                    if st.selection.foreign_primary(gesture, origin_window, &norm) {
                        return None;
                    }
                    if st.selection.accept_linux_hotkey_selection(&norm, Duration::from_secs(6)) {
                        Some(norm)
                    } else {
                        None
                    }
                });

                #[cfg(not(target_os = "macos"))]
                let raw = raw.map(|t| (t, None));
                raw
            };
            if st.hover.seq.load(Ordering::SeqCst) != gen
                || st.selection.current_gesture_id() != gesture
            {
                return;
            }
            #[cfg(target_os = "macos")]
            if crate::platform::apple::pid() != origin {
                return;
            }
            if let Some((txt, sel_rect)) = selected {
                ctx.ui.hide_window(WindowId::Pop);
                super::present_selection(&ctx, &txt, sel_rect).await;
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
        if st.hover.seq.load(Ordering::SeqCst) != gen {
            return;
        }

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
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
        }

        if !is_none_mode {
            ctx.emit_hover_state(gen, HoverStatePayload::Focusing);
        }

        let (hx, hy) = place_avoiding_cursor(ctx.ui.as_ref(), x, y, 320, 180, sw, sh);
        let dpi_scale = monitor_scale_at(ctx.ui.as_ref(), x, y) as f32;

        let st_uia = Arc::clone(&ctx.state);
        let (uia_res, is_desktop) = tokio::task::spawn_blocking(move || {
            if st_uia.hover.seq.load(Ordering::SeqCst) != gen {
                return Default::default();
            }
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
                if st.hover.seq.load(Ordering::SeqCst) != gen {
                    return;
                }
                ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                ctx.emit_hover_state(
                    gen,
                    HoverStatePayload::NeedAuth {
                        title: None,
                        message: None,
                    },
                );
                return;
            }

            // Acquire the single hover OCR permit BEFORE screen capture / pixel allocation
            // so rapid triggers never pile up full RGB crops in memory while waiting.
            // Older waiters wake immediately via `hover_ocr_notify()` as soon as `hover.seq` advances.
            let ocr_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
            let ocr_permit = loop {
                if st.hover.seq.load(Ordering::SeqCst) != gen {
                    return;
                }
                let notified = hover_ocr_notify().notified();
                let acq = tokio::time::timeout_at(
                    ocr_deadline,
                    hover_ocr_semaphore().acquire_owned(),
                );
                tokio::select! {
                    biased;
                    _ = notified => {
                        if st.hover.seq.load(Ordering::SeqCst) != gen {
                            return;
                        }
                    }
                    res = acq => {
                        match res {
                            Ok(Ok(permit)) => break permit,
                            Ok(Err(_)) => return,
                            Err(_) => {
                                let next = gen.wrapping_add(1);
                                if st
                                    .hover
                                    .seq
                                    .compare_exchange(gen, next, Ordering::SeqCst, Ordering::SeqCst)
                                    .is_ok()
                                    && !is_none_mode
                                {
                                    ctx.emit_hover_state(
                                        next,
                                        HoverStatePayload::Miss {
                                            message: Some("取词超时，请重试".into()),
                                        },
                                    );
                                }
                                return;
                            }
                        }
                    }
                }
            };
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                drop(ocr_permit);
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
            let cap_oy = if cfg!(target_os = "macos") { cap_h / 2 } else { (65.0 * cap_scale).round() as i32 };
            #[cfg(target_os = "macos")]
            if origin == 0 || crate::platform::apple::pid() != origin {
                drop(ocr_permit);
                return;
            }
            #[cfg(target_os = "macos")]
            let capture_start = Instant::now();
            let crop_opt = match tokio::time::timeout_at(
                ocr_deadline,
                st.capturer.capture_region_anchored(
                    x - cap_ox, y - cap_oy, cap_w, cap_h, x, y, sw, sh,
                ),
            )
            .await
            {
                Ok(opt) => opt,
                Err(_) => {
                    drop(ocr_permit);
                    let next = gen.wrapping_add(1);
                    if st
                        .hover
                        .seq
                        .compare_exchange(gen, next, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                        && !is_none_mode
                    {
                        ctx.emit_hover_state(
                            next,
                            HoverStatePayload::Miss {
                                message: Some("取词超时，请重试".into()),
                            },
                        );
                    }
                    return;
                }
            };
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                drop(ocr_permit);
                return;
            }

            #[cfg(target_os = "macos")]
            crate::core::log::info("hover", &format!(
                "request={gen} pre_capture_ms={} capture_ms={} captured={}",
                capture_start.duration_since(started).as_millis(),
                capture_start.elapsed().as_millis(), crop_opt.is_some(),
            ));
            if !is_none_mode {
                ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                ctx.emit_hover_state(gen, HoverStatePayload::Focusing);
            }

            #[cfg(target_os = "macos")]
            if crop_opt.is_none() {
                drop(ocr_permit);
                if !is_none_mode {
                    ctx.emit_hover_state(gen, HoverStatePayload::Miss {
                        message: Some("截图失败，请检查屏幕录制权限".into()),
                    });
                }
                return;
            }

            if crop_opt.is_none()
                && (st.capturer.needs_wayland_auth() || st.capturer.needs_monitor_reauth())
            {
                drop(ocr_permit);
                let is_multi = st.capturer.needs_monitor_reauth();
                ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                ctx.emit_hover_state(
                    gen,
                    if is_multi {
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
                    },
                );
                return;
            }

            let cfg_ocr = ctx.state.config_snapshot();
            let hints = HoverOcrHints {
                is_desktop,
                uia_words: uia_res.context_words,
                dpi_scale,
                ocr_route: cfg_ocr.ocr.hover.clone(),
                ocr_cpu_threads: cfg_ocr.ocr.cpu_threads,
            };
            match crop_opt {
                Some((crop, ax, ay, sx, sy)) => {
                    let rx = ((x - ax) as f32 * sx).round() as i32;
                    let ry = ((y - ay) as f32 * sy).round() as i32;
                    let st_ocr = Arc::clone(&ctx.state);
                    // Hold the owned semaphore permit inside the blocking worker so it is only
                    // released once the worker actually exits (preventing pileups on timeout).
                    let task = tokio::task::spawn_blocking(move || {
                        let _permit = ocr_permit;
                        ocr_word_at_crop_cancellable(
                            &crop,
                            rx,
                            ry,
                            &hints,
                            Some((&st_ocr.hover.seq, gen)),
                        )
                    });
                    match tokio::time::timeout_at(ocr_deadline, task).await {
                        Ok(result) => result.ok().flatten(),
                        Err(_) => {
                            // Invalidate the blocking worker too so it cancels at the next checkpoint.
                            let next = gen.wrapping_add(1);
                            if st.hover.seq.compare_exchange(
                                gen, next, Ordering::SeqCst, Ordering::SeqCst,
                            ).is_ok() && !is_none_mode {
                                ctx.emit_hover_state(next, HoverStatePayload::Miss {
                                    message: Some("取词超时，请重试".into()),
                                });
                            }
                            return;
                        }
                    }
                }
                None => {
                    drop(ocr_permit);
                    None
                }
            }
        };
        if st.hover.seq.load(Ordering::SeqCst) != gen {
            return;
        }

        #[cfg(target_os = "macos")]
        if crate::platform::apple::pid() != origin {
            // A focus change during Vision must not strand the focusing card.
            if !is_none_mode && st.hover.seq.compare_exchange(
                gen, gen.wrapping_add(1), Ordering::SeqCst, Ordering::SeqCst,
            ).is_ok() {
                crate::controller::hide_window(&ctx, WindowId::Hover);
            }
            return;
        }
        #[cfg(target_os = "macos")]
        crate::core::log::info("hover", &format!(
            "request={gen} recognition_complete_ms={} hit={}",
            started.elapsed().as_millis(), word_opt.is_some(),
        ));
        let Some(word) = word_opt.filter(|w| !w.trim().is_empty()) else {
            crate::core::log::info("hover", &format!("miss at ({x},{y}) desktop={is_desktop}"));
            if !is_none_mode {
                ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                ctx.emit_hover_state(
                    gen,
                    HoverStatePayload::Miss {
                        message: Some("未识别到单词".into()),
                    },
                );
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
            !used_uia_direct,
        )
        .await;
    });
}

pub fn handle_hover_manual_lookup(ctx: Arc<AppContext>, raw_word: String) {
    let word = raw_word.trim().to_string();
    if word.is_empty() {
        return;
    }
    let gen = ctx.state.hover.seq.fetch_add(1, Ordering::SeqCst) + 1;
    crate::runtime::spawn(async move {
        lookup_and_emit_hover(&ctx, gen, word, None, None, false, false, false).await;
    });
}

fn clean_selection_for_lookup(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(tech) = crate::core::text::preserve_tech_token(&collapsed) {
        return tech;
    }
    let trimmed = collapsed.trim_matches([
        '"', '\'', '`', '(', ')', '[', ']', '{', '}', ',', '.', ';', ':', '!', '?', '，', '。',
        '；', '：', '！', '？', '“', '”', '‘', '’', '（', '）', '【', '】', '《', '》',
    ]);
    truncate_chars(trimmed.trim(), 120)
}

/// Look up a user-selected word/phrase directly in the compact dictionary card (`HoverWindow`),
/// independent from `translate_selection` (which defaults to sentence translation / overlay).
pub fn handle_hover_selection_lookup(
    ctx: Arc<AppContext>,
    raw_text: String,
    sel_rect: Option<[i32; 4]>,
) {
    let word = clean_selection_for_lookup(&raw_text);
    if word.is_empty() {
        return;
    }
    let gen = ctx.state.hover.seq.fetch_add(1, Ordering::SeqCst) + 1;
    crate::runtime::spawn(async move {
        let cursor = tokio::task::spawn_blocking(probe_exact_cursor)
            .await
            .ok()
            .flatten();
        // Keep the compact dictionary card anchored to the live cursor so "auto-hide when
        // pointer leaves card" never dismisses it immediately after a mouse gesture.
        let (origin, popup_pos) = if let Some((cx, cy, sw, sh)) = cursor {
            let (hx, hy) = place_avoiding_cursor(ctx.ui.as_ref(), cx, cy, 320, 140, sw, sh);
            (Some((cx, cy)), Some((hx, hy)))
        } else if let Some([rx, ry, rw, rh]) = sel_rect {
            let ax = rx + rw / 2;
            let ay = ry + rh;
            let (hx, hy) = place_avoiding_cursor(ctx.ui.as_ref(), ax, ay, 320, 140, 1920, 1080);
            (Some((ax, ay)), Some((hx, hy)))
        } else {
            (None, Some((420, 300)))
        };
        lookup_and_emit_hover(&ctx, gen, word, origin, popup_pos, true, true, false).await;
    });
}

fn modifier_display_name(modifier: &str) -> &'static str {
    match modifier {
        "alt" => {
            if cfg!(target_os = "macos") {
                "⌥ Option"
            } else {
                "Alt"
            }
        }
        "shift" => {
            if cfg!(target_os = "macos") {
                "⇧ Shift"
            } else {
                "Shift"
            }
        }
        _ => {
            if cfg!(target_os = "macos") {
                "⌃ Control"
            } else {
                "Ctrl"
            }
        }
    }
}

/// Toggle modifier-free hover lookup ("hover only, using `hover_lookup_delay_ms`").
/// Turning it on remembers the previous hover enabled flag and modifier; turning it off restores them.
pub fn handle_toggle_hover_free(ctx: &Arc<AppContext>) {
    let cur = ctx.state.config_snapshot();
    let is_free_active = cur.enable_hover_lookup && cur.hover_lookup_modifier == "none";

    let (next, msg) = if !is_free_active {
        let prev_mod = match cur.hover_lookup_modifier.as_str() {
            "alt" => "alt",
            "shift" => "shift",
            _ => "ctrl",
        };
        ctx.state
            .hover
            .save_free_restore(cur.enable_hover_lookup, prev_mod.to_string());
        let next = ctx.state.update_config(|c| {
            c.enable_hover_lookup = true;
            c.hover_lookup_modifier = "none".into();
        });
        let msg = format!(
            "免按键悬停已开启 · {} ms",
            next.hover_lookup_delay_ms
        );
        (next, msg)
    } else {
        let restore = ctx.state.hover.take_free_restore().unwrap_or(
            crate::state::HoverFreeRestore {
                enable_hover_lookup: true,
                modifier: "ctrl".into(),
            },
        );
        let next = ctx.state.update_config(|c| {
            c.enable_hover_lookup = restore.enable_hover_lookup;
            c.hover_lookup_modifier = restore.modifier.clone();
        });
        if !ctx.state.hover.editing.load(Ordering::SeqCst) {
            ctx.state.hover.seq.fetch_add(1, Ordering::SeqCst);
            if !next.enable_hover_lookup {
                ctx.destroy_window(WindowId::Hover);
            } else {
                crate::controller::hide_window(ctx, WindowId::Hover);
            }
        }
        let msg = if next.enable_hover_lookup {
            format!(
                "免按键悬停已关闭 · 恢复 {}",
                modifier_display_name(&next.hover_lookup_modifier)
            )
        } else {
            "免按键悬停已关闭".into()
        };
        (next, msg)
    };

    ctx.state.sync_listener_config(&next);
    notify_listener_config_changed();
    ctx.ui.emit(UiEvent::ConfigChanged);
    ctx.ui.emit(UiEvent::ShowToast {
        message: msg,
        active: !is_free_active,
    });

    let st = Arc::clone(&ctx.state);
    crate::runtime::spawn(async move {
        let _ = st.persist_current_config_serialized().await;
    });
}

fn hover_result_lacks_meaning(
    word: &str,
    target_lang: &str,
    res: &crate::services::TranslationResult,
) -> bool {
    !crate::core::cache::hover_result_has_valid_meaning(word, target_lang, res)
}

/// Generate up to 2 high-precision single-substitution OCR confusable candidates for
/// monospace/small-font English misreads (e.g. `atchemy` -> `alchemy` where WinRT OCR
/// confuses serif-`l` with `t`, or `hovero`/`hover0` -> `hover` when a trailing `。`
/// is fused into the word). Only invoked when a primary dictionary lookup returns no entry,
/// so real words (`hero`, `video`, `studio`, etc.) pay zero extra cost.
fn ocr_confusable_candidates(word: &str) -> Vec<String> {
    if word.len() < 4 || word.len() > 28 {
        return Vec::new();
    }
    let bytes = word.as_bytes();
    let all_alpha = bytes.iter().all(|b| b.is_ascii_alphabetic());
    let trailing_zero_alpha = bytes.last() == Some(&b'0')
        && bytes[..bytes.len() - 1].iter().all(|b| b.is_ascii_alphabetic());
    if !all_alpha && !trailing_zero_alpha {
        return Vec::new();
    }
    let mut out = Vec::new();
    // 0. Trailing `o`/`O`/`0` fused from CJK full stop `。` (e.g. `hovero` -> `hover`)
    if matches!(bytes.last(), Some(b'o' | b'O' | b'0')) && bytes.len() >= 4 {
        let stem = &word[..word.len() - 1];
        if stem.bytes().all(|b| b.is_ascii_alphabetic()) {
            out.push(stem.to_string());
        }
    }
    if !all_alpha {
        return out;
    }
    // 1. `t` -> `l` (most common monospace serif-l misread, e.g. `atchemy` -> `alchemy`)
    for (i, &b) in bytes.iter().enumerate() {
        if b == b't' {
            let mut cand = bytes.to_vec();
            cand[i] = b'l';
            if let Ok(s) = String::from_utf8(cand) {
                if !out.contains(&s) {
                    out.push(s);
                    if out.len() >= 2 {
                        return out;
                    }
                }
            }
        }
    }
    // 2. `rn` -> `m`
    if let Some(pos) = word.find("rn") {
        let mut s = String::with_capacity(word.len() - 1);
        s.push_str(&word[..pos]);
        s.push('m');
        s.push_str(&word[pos + 2..]);
        if !out.contains(&s) && out.len() < 2 {
            out.push(s);
        }
    }
    out
}

/// Build an ordered, deduplicated list of enabled hover services (primary + at most 1 fallback).
/// Delegates to the unified routing helper so auto-translate & word/sentence settings match.
fn resolve_hover_candidates(
    cfg: &crate::core::config::AppConfig,
    word: &str,
) -> Result<Vec<String>, &'static str> {
    let is_word = crate::core::text::is_single_word_query(word);
    crate::services::select_hover_services(cfg, is_word)
}

#[allow(clippy::too_many_arguments)]
async fn lookup_and_emit_hover(
    ctx: &Arc<AppContext>,
    gen: u64,
    mut word: String,
    origin_pos: Option<(i32, i32)>,
    popup_pos: Option<(i32, i32)>,
    show_now: bool,
    allow_spell_retry: bool,
    allow_ocr_confusables: bool,
) {
    let st = &ctx.state;
    let cfg = st.config_snapshot();
    let detected = detect_language(&word);
    let target = resolve_target_language(detected, "auto");

    let mut candidates = match resolve_hover_candidates(&cfg, &word) {
        Ok(list) => list,
        Err(msg) => {
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
            if show_now {
                if let Some((hx, hy)) = popup_pos {
                    ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
                }
            }
            let mut err_res = crate::services::empty_result("none", &word, &target);
            err_res.query_id = gen;
            err_res.error = Some(msg.into());
            ctx.emit_hover_state(
                gen,
                HoverStatePayload::Result {
                    word,
                    corrected_from: None,
                    result: Box::new(err_res),
                },
            );
            return;
        }
    };

    // When hover service is "auto" and the primary recently failed/timed out repeatedly,
    // temporarily try the healthy backup first so hover stays responsive.
    if cfg.hover_service == "auto"
        && candidates.len() > 1
        && is_hover_service_in_cooldown(&candidates[0])
        && !is_hover_service_in_cooldown(&candidates[1])
    {
        candidates.swap(0, 1);
    }

    let service_fp = |cfg_ref: &crate::core::config::AppConfig, sid: &str| -> u64 {
        cfg_ref
            .services
            .get(sid)
            .map(crate::services::service_config_fingerprint)
            .unwrap_or(0)
    };

    let primary_svc = candidates[0].clone();
    let primary_fp = service_fp(&cfg, &primary_svc);
    let mut primary_cached = st
        .engine
        .lookup_cached_full(&primary_svc, &cfg, &word, "auto", &target)
        .filter(|hit| !hover_result_lacks_meaning(&word, &target, hit))
        .map(|mut c| {
            c.query_id = gen;
            c.timing_ms = 0;
            c
        });
    if primary_cached.is_none() && cfg.keep_hover_cache {
        primary_cached = crate::core::cache::get_hover_word_cache_async(
            &primary_svc,
            primary_fp,
            &target,
            &word,
        )
        .await
        .map(|mut c| {
            c.query_id = gen;
            c
        });
    }

    if st.hover.seq.load(Ordering::SeqCst) != gen {
        return;
    }
    if show_now {
        if let Some((hx, hy)) = popup_pos {
            ctx.ui.show_popup_at(WindowId::Hover, hx, hy);
        }
    }
    if primary_cached.is_none() {
        ctx.emit_hover_state(gen, HoverStatePayload::Loading { word: word.clone() });
    }

    let overall_deadline = tokio::time::Instant::now() + Duration::from_millis(8500);

    let query_candidates = |q: String, tgt: String, skip_primary_cache: bool| {
        let eng = st.engine.clone();
        let cfg_c = cfg.clone();
        let cands = candidates.clone();
        let st_c = Arc::clone(&ctx.state);
        async move {
            let mut primary_res: Option<crate::services::TranslationResult> = None;
            let mut last_res: Option<crate::services::TranslationResult> = None;
            let mut primary_fail_reason: Option<&'static str> = None;

            for (idx, svc_id) in cands.iter().enumerate() {
                if st_c.hover.seq.load(Ordering::SeqCst) != gen {
                    break;
                }
                // Check disk cache per candidate service off the async runtime thread
                if cfg_c.keep_hover_cache && !(idx == 0 && skip_primary_cache) {
                    let fp = service_fp(&cfg_c, svc_id);
                    if let Some(mut hit) =
                        crate::core::cache::get_hover_word_cache_async(svc_id, fp, &tgt, &q).await
                    {
                        hit.query_id = gen;
                        if idx > 0 {
                            if let Some(reason) = primary_fail_reason {
                                hit.service_name = format!("{} · {reason}回退", hit.service_name);
                            }
                        }
                        return hit;
                    }
                }

                let now = tokio::time::Instant::now();
                let remaining = overall_deadline.saturating_duration_since(now);
                if remaining.is_zero() {
                    break;
                }
                let is_ai = svc_id == "claude"
                    || cfg_c
                        .services
                        .get(svc_id)
                        .map(|s| !s.builtin)
                        .unwrap_or(false);
                let step_budget = remaining.min(Duration::from_millis(if is_ai {
                    6500
                } else {
                    4500
                }));

                let res = match tokio::time::timeout(
                    step_budget,
                    eng.translate_one(gen, svc_id, &cfg_c, &q, "auto", &tgt, false, |_| {}),
                )
                .await
                {
                    Ok(r) => r,
                    Err(_) => {
                        let mut r = crate::services::empty_result(svc_id, &q, &tgt);
                        r.query_id = gen;
                        r.error = Some("查询超时，请重试".into());
                        if idx == 0 {
                            primary_fail_reason = Some("超时");
                        }
                        r
                    }
                };

                if !hover_result_lacks_meaning(&q, &tgt, &res) {
                    record_hover_service_ok(svc_id);
                    let mut out = res;
                    if idx > 0 {
                        if let Some(reason) = primary_fail_reason {
                            out.service_name = format!("{} · {reason}回退", out.service_name);
                        }
                    }
                    return out;
                }

                // Evict echoed/meaningless response from in-memory TtlCache so hover
                // does not keep replaying it while leaving normal translation intact.
                if res.error.is_none() {
                    eng.evict_cache_entry(svc_id, &cfg_c, &q, "auto", &tgt);
                    if idx == 0 {
                        primary_fail_reason = Some("无释义");
                    }
                } else {
                    record_hover_service_fail(svc_id);
                    if idx == 0 && primary_fail_reason.is_none() {
                        primary_fail_reason = Some("失败");
                    }
                }
                if idx == 0 {
                    primary_res = Some(res);
                } else {
                    last_res = Some(res);
                }
            }

            let mut fallback = primary_res
                .or(last_res)
                .unwrap_or_else(|| crate::services::empty_result(&cands[0], &q, &tgt));
            fallback.query_id = gen;
            if fallback.error.is_none() && hover_result_lacks_meaning(&q, &tgt, &fallback) {
                fallback.translated_text.clear();
                fallback.parts.clear();
                fallback.error = Some("未找到释义".into());
            }
            fallback
        }
    };

    let hit_primary_cache = primary_cached.is_some();
    let mut res = match primary_cached {
        Some(cached) => cached,
        None => query_candidates(word.clone(), target.clone(), true).await,
    };

    if st.hover.seq.load(Ordering::SeqCst) != gen {
        return;
    }

    let mut corrected_from: Option<String> = None;
    // Before accepting a machine-translator transliteration (e.g. Google "atchemy" -> "阿切米")
    // when the primary dictionary found no entry for an OCR-captured English word, try up to 2
    // local monospace OCR confusable fixes (e.g. `t` -> `l` for `atchemy` -> `alchemy`) on the
    // primary dictionary service only.
    let primary_is_dict = matches!(primary_svc.as_str(), "bing_dict" | "youdao" | "freedict");
    if allow_ocr_confusables
        && detected == "en"
        && primary_is_dict
        && (res.service_id != primary_svc || hover_result_lacks_meaning(&word, &target, &res))
        && res.parts.is_empty()
        && tokio::time::Instant::now() < overall_deadline
    {
        for cand in ocr_confusable_candidates(&word) {
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
            let rem = overall_deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            if let Ok(cand_res) = tokio::time::timeout(
                rem.min(Duration::from_millis(2500)),
                st.engine.translate_one(
                    gen,
                    &primary_svc,
                    &cfg,
                    &cand,
                    "auto",
                    &target,
                    false,
                    |_| {},
                ),
            )
            .await
            {
                if st.hover.seq.load(Ordering::SeqCst) != gen {
                    return;
                }
                if !cand_res.parts.is_empty() && !hover_result_lacks_meaning(&cand, &target, &cand_res)
                {
                    corrected_from = Some(word);
                    word = cand;
                    res = cand_res;
                    break;
                }
            }
        }
    }

    if allow_spell_retry
        && cfg.hover_spell_suggest
        && detected == "en"
        && hover_result_lacks_meaning(&word, &target, &res)
        && tokio::time::Instant::now() < overall_deadline
    {
        let rem = overall_deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Ok(Some(sug)) = tokio::time::timeout(
            rem.min(Duration::from_millis(2000)),
            crate::services::spell::fetch_spell_suggestion(&st.engine.http_client(), &word),
        )
        .await
        {
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
            let sug_res = query_candidates(sug.clone(), target.clone(), false).await;
            if st.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
            if !hover_result_lacks_meaning(&sug, &target, &sug_res) {
                corrected_from = Some(word);
                word = sug;
                res = sug_res;
            }
        }
        // Re-check sequence even when spell suggestion timed out or returned None.
        if st.hover.seq.load(Ordering::SeqCst) != gen {
            return;
        }
    }

    if st.hover.seq.load(Ordering::SeqCst) != gen {
        return;
    }

    // Persist ONLY under the actual responding service_id, and ONLY when valid and not
    // already served unchanged from the primary cache.
    if cfg.keep_hover_cache
        && (!hit_primary_cache || corrected_from.is_some())
        && !hover_result_lacks_meaning(&word, &target, &res)
    {
        let svc_save = res.service_id.clone();
        let tgt_save = target.clone();
        let word_save = word.clone();
        let mut res_save = res.clone();
        // Strip transient fallback badge before persisting under the actual service's own key
        if let Some(scfg) = cfg.services.get(&svc_save) {
            if !scfg.name.is_empty() {
                res_save.service_name = scfg.name.clone();
            }
        }
        let fp_save = service_fp(&cfg, &svc_save);
        drop(tokio::task::spawn_blocking(move || {
            crate::core::cache::put_hover_word_cache(
                &svc_save, fp_save, &tgt_save, &word_save, &res_save,
            );
        }));
    }
    if st.hover.seq.load(Ordering::SeqCst) != gen {
        return;
    }
    if cfg.hover_auto_speak && !hover_result_lacks_meaning(&word, &target, &res) {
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
            cfg.effective_tts_policy(),
        );
    }
    if cfg.hover_auto_favorite
        && !hover_result_lacks_meaning(&word, &target, &res)
        && crate::core::text::is_single_word_query(&word)
    {
        let (phonetic, meaning) = format_hover_vocab_fields(&res);
        let lang = if res.detected_lang.trim().is_empty() {
            detected.to_string()
        } else {
            res.detected_lang.clone()
        };
        let ctx_fav = Arc::clone(ctx);
        let word_fav = word.clone();
        crate::runtime::spawn(async move {
            if ctx_fav.state.hover.seq.load(Ordering::SeqCst) != gen {
                return;
            }
            let _ = crate::controller::add_vocab_if_missing(
                &ctx_fav,
                word_fav,
                phonetic,
                meaning,
                lang,
                None,
            )
            .await;
        });
    }
    ctx.emit_hover_state(
        gen,
        HoverStatePayload::Result {
            word,
            corrected_from,
            result: Box::new(res),
        },
    );
    if cfg.hover_hide_on_move {
        if let (Some(orig), Some(pop)) = (origin_pos, popup_pos) {
            spawn_hover_move_watcher(Arc::clone(ctx), gen, orig, pop);
        }
    }
}

fn format_hover_vocab_fields(res: &crate::services::TranslationResult) -> (String, String) {
    let phonetic = res
        .phonetics
        .iter()
        .take(2)
        .map(|p| {
            if p.accent.is_empty() {
                p.text.clone()
            } else {
                format!("{} {}", p.accent, p.text)
            }
        })
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("  ");
    let meaning = if !res.translated_text.trim().is_empty() {
        res.translated_text.trim().to_string()
    } else {
        res.parts
            .iter()
            .filter_map(|p| {
                let m = p.means.join("；");
                if m.is_empty() {
                    None
                } else if p.pos.is_empty() {
                    Some(m)
                } else {
                    Some(format!("{} {m}", p.pos))
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    (phonetic, meaning)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_priority_requires_a_shared_enabled_modifier() {
        let mut cfg = crate::core::config::AppConfig {
            selection_trigger_mode: "both".into(),
            hover_lookup_modifier: "ctrl".into(),
            ..Default::default()
        };
        cfg.hotkeys.insert("translate_selection".into(), "Ctrl".into());
        assert!(shared_modifier(&cfg));
        cfg.selection_trigger_mode = "popup".into();
        assert!(!shared_modifier(&cfg));
        cfg.selection_trigger_mode = "hotkey".into();
        assert!(shared_modifier(&cfg));
        cfg.hover_lookup_modifier = "alt".into();
        assert!(!shared_modifier(&cfg));
        cfg.hover_lookup_modifier = "ctrl".into();
        cfg.hotkeys.insert("translate_selection".into(), "Ctrl+C".into());
        assert!(!shared_modifier(&cfg));
    }

    #[test]
    fn hover_candidates_respect_disabled_services_and_never_hardcode() {
        let mut cfg = crate::core::config::AppConfig::default();
        for s in cfg.services.values_mut() {
            s.enabled = false;
        }
        cfg.hover_service = "auto".into();
        assert!(resolve_hover_candidates(&cfg, "hello").is_err());

        // Only bing_dict enabled: must return strictly ["bing_dict"] with no hardcoded youdao fallback
        if let Some(s) = cfg.services.get_mut("bing_dict") {
            s.enabled = true;
        }
        assert_eq!(
            resolve_hover_candidates(&cfg, "hello").unwrap(),
            vec!["bing_dict".to_string()]
        );

        // Specifying a disabled service must return Err rather than silently querying it
        cfg.hover_service = "youdao".into();
        assert!(resolve_hover_candidates(&cfg, "hello").is_err());

        // Enabling youdao and google: specified youdao + 1 enabled fallback in order
        if let Some(s) = cfg.services.get_mut("youdao") {
            s.enabled = true;
        }
        if let Some(s) = cfg.services.get_mut("google") {
            s.enabled = true;
        }
        let cands = resolve_hover_candidates(&cfg, "hello").unwrap();
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0], "youdao");
        assert_ne!(cands[1], "youdao");
    }

    #[test]
    fn clean_selection_for_lookup_trims_outer_punctuation_but_keeps_inner_word_chars() {
        assert_eq!(clean_selection_for_lookup("  \"ephemeral,\" \n"), "ephemeral");
        assert_eq!(clean_selection_for_lookup("（well-known）"), "well-known");
        assert_eq!(clean_selection_for_lookup("don't!"), "don't");
        assert_eq!(clean_selection_for_lookup("   ...  "), "");
    }

    #[test]
    fn ocr_confusable_candidates_fixes_monospace_l_as_t() {
        assert_eq!(ocr_confusable_candidates("atchemy"), vec!["alchemy".to_string()]);
        assert_eq!(ocr_confusable_candidates("rnachine"), vec!["machine".to_string()]);
        assert!(ocr_confusable_candidates("cat").is_empty());
    }
}
