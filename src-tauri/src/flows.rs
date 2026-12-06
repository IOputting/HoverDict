use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

use crate::core::lang::{detect_language, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::truncate_chars;
use crate::platform::clipboard::write_clipboard;
use crate::platform::cursor::{probe_exact_cursor, query_pointer_fast};
use crate::platform::ocr::{
    capture_interactive_area, ocr_image_file, ocr_word_at_crop_with_hints, HoverOcrHints,
};
#[cfg(not(target_os = "linux"))]
use crate::platform::selection::TargetCtx;
use crate::platform::selection;
use crate::platform::send_notification;
use crate::platform::tts::speak_start;
use crate::state::{AppState, PendingSelection, MAX_SELECTION_CHARS};
use crate::window::{
    clamp_pos_for_app, hide_mini, maybe_stop_tts, query_in_mini, show_managed_window,
    show_popup_at, toggle_mini,
};

#[cfg(target_os = "linux")]
fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(target_os = "linux")]
async fn capture_via_pipewire_snip(app: &AppHandle) -> Option<Option<std::path::PathBuf>> {
    let st = app.state::<AppState>();
    let (cx, cy, sw, sh) = tokio::task::spawn_blocking(probe_exact_cursor)
        .await
        .ok()
        .flatten()
        .unwrap_or((0, 0, 0, 0));
    let (frame, mon_x, mon_y, mon_w, mon_h) = st
        .capturer
        .grab_full_frame_at(cx, cy, sw, sh)
        .await?;
    let jpeg_bytes = tokio::task::spawn_blocking({
        let f = frame.clone();
        move || {
            let mut buf = std::io::Cursor::new(Vec::new());
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 92);
            if enc.encode_image(&f).is_ok() {
                buf.into_inner()
            } else {
                Vec::new()
            }
        }
    })
    .await
    .ok()?;
    if jpeg_bytes.is_empty() {
        return None;
    }
    let data_url = format!("data:image/jpeg;base64,{}", encode_base64(&jpeg_bytes));
    *st.snip_data_url.lock().unwrap_or_else(|e| e.into_inner()) = data_url;

    let (tx, rx) = tokio::sync::oneshot::channel();
    *st.snip_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

    let app_w = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(old) = app_w.get_webview_window("snip") {
            let _ = old.destroy();
        }
        let _ = tauri::WebviewWindowBuilder::new(
            &app_w,
            "snip",
            tauri::WebviewUrl::App("index.html#snip".into()),
        )
        .title("HoverDict Snip")
        .position(mon_x as f64, mon_y as f64)
        .inner_size(mon_w.max(320) as f64, mon_h.max(200) as f64)
        .decorations(false)
        .fullscreen(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(true)
        .visible(false)
        .build();
    });

    let app_fb = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let app_fb2 = app_fb.clone();
        let _ = app_fb.run_on_main_thread(move || {
            if let Some(w) = app_fb2.get_webview_window("snip") {
                if !w.is_visible().unwrap_or(false) {
                    let _ = w.set_fullscreen(true);
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
        });
    });

    let rect = match tokio::time::timeout(Duration::from_secs(60), rx).await {
        Ok(Ok(r)) => r,
        _ => {
            let app_c = app.clone();
            let _ = app.run_on_main_thread(move || {
                if let Some(w) = app_c.get_webview_window("snip") {
                    let _ = w.destroy();
                }
            });
            None
        }
    };
    *st.snip_data_url.lock().unwrap_or_else(|e| e.into_inner()) = String::new();

    let Some([x0, y0, x1, y1]) = rect else {
        return Some(None);
    };
    let fw = frame.width();
    let fh = frame.height();
    let px0 = ((x0.clamp(0.0, 1.0) * fw as f64).round() as u32).min(fw.saturating_sub(1));
    let py0 = ((y0.clamp(0.0, 1.0) * fh as f64).round() as u32).min(fh.saturating_sub(1));
    let px1 = ((x1.clamp(0.0, 1.0) * fw as f64).round() as u32).min(fw);
    let py1 = ((y1.clamp(0.0, 1.0) * fh as f64).round() as u32).min(fh);
    if px1 <= px0 + 6 || py1 <= py0 + 6 {
        return Some(None);
    }
    let out = std::env::temp_dir().join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
    let out_c = out.clone();
    let ok = tokio::task::spawn_blocking(move || {
        let crop = image::imageops::crop_imm(&frame, px0, py0, px1 - px0, py1 - py0).to_image();
        crop.save(&out_c).is_ok()
    })
    .await
    .unwrap_or(false);
    if ok && out.exists() {
        Some(Some(out))
    } else {
        Some(None)
    }
}

pub fn run_ocr_flow(app: AppHandle, silent: bool) {
    if app
        .state::<AppState>()
        .ocr_capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let (tx_hid, rx_hid) = tokio::sync::oneshot::channel::<bool>();
        let app_hide = app.clone();
        let _ = app.run_on_main_thread(move || {
            let st = app_hide.state::<AppState>();
            let mut hid_any = false;
            for lbl in ["mini", "pop", "hover"] {
                if let Some(w) = app_hide.get_webview_window(lbl) {
                    if w.is_visible().unwrap_or(false) {
                        hid_any = true;
                        if lbl == "mini" {
                            hide_mini(&w, &st);
                        } else {
                            let _ = w.hide();
                        }
                    }
                }
            }
            let _ = tx_hid.send(hid_any);
        });
        if rx_hid.await.unwrap_or(false) {
            tokio::time::sleep(Duration::from_millis(160)).await;
        } else {
            #[cfg(target_os = "linux")]
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let path_opt = {
            #[cfg(target_os = "linux")]
            {
                let has_pw = !app.state::<AppState>().capturer.needs_wayland_auth();
                if has_pw {
                    match capture_via_pipewire_snip(&app).await {
                        Some(res) => res,
                        None => capture_interactive_area().await,
                    }
                } else {
                    capture_interactive_area().await
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                capture_interactive_area().await
            }
        };

        let app_clear = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            app_clear
                .state::<AppState>()
                .ocr_capturing
                .store(false, Ordering::SeqCst);
        });

        let Some(path) = path_opt else {
            return;
        };
        let res = tokio::task::spawn_blocking({
            let p = path.clone();
            move || ocr_image_file(&p)
        })
        .await;

        let _ = std::fs::remove_file(&path);

        match res {
            Ok(Ok(text)) if !text.trim().is_empty() => {
                if silent {
                    write_clipboard(&text);
                    let preview: String = text.chars().take(60).collect();
                    send_notification("HoverDict OCR", &format!("已复制识别文字\n{preview}"));
                } else {
                    query_in_mini(&app, &text);
                }
            }
            Ok(Ok(_)) => send_notification("HoverDict OCR", "未识别到文字"),
            Ok(Err(e)) => {
                crate::core::log::warn("ocr", &e);
                send_notification("HoverDict OCR", &e);
            }
            Err(_) => {}
        }
    });
}

pub fn handle_action(app: &AppHandle, action: &str, payload: Option<String>) {
    let norm = action.replace('-', "_");
    match norm.as_str() {
        "toggle_mini" => toggle_mini(app),
        "show_mini" => show_managed_window(app, "mini"),
        "translate_selection" => {
            let app_c = app.clone();
            tauri::async_runtime::spawn(async move {
                let txt = tokio::task::spawn_blocking(|| {
                    let ctx = selection::capture_target_ctx(None);
                    selection::read_selection_or_clipboard(Some(&ctx))
                })
                .await
                .unwrap_or_default();
                if txt.is_empty() {
                    show_managed_window(&app_c, "mini");
                } else {
                    query_in_mini(&app_c, &txt);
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
            if let Ok(Some((x, y, sw, sh))) = pos_res {
                let (px, py) = clamp_pos_for_app(&app_c, x + 4, y + 6, 36, 36, sw, sh);
                show_popup_at(&app_c, "pop", px, py);
                let _ = app_c.emit_to("pop", "pop-show", ());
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
                    if !is_multi_click && (started_on_text || likely_text) {
                        *st.pending_selection.lock_safe() = PendingSelection::Deferred { ctx };
                    } else {
                        return;
                    }
                }
            }

            let (px, py) = clamp_pos_for_app(&app_c, x + 4, y + 6, 36, 36, sw, sh);
            show_popup_at(&app_c, "pop", px, py);
            let _ = app_c.emit_to("pop", "pop-show", ());
        }
    });
}

pub fn handle_hover_trigger(app_c: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let st = app_c.state::<AppState>();
        if st.ocr_capturing.load(Ordering::SeqCst) {
            return;
        }
        let is_none_mode = st
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hover_lookup_modifier
            == "none";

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

            if crop_opt.is_none() && st.capturer.needs_wayland_auth() {
                if let Ok(mut c) = st.config.lock() {
                    c.screencast_restore_token.clear();
                    let _ = c.save();
                }
                let _ = app_c.emit_to(
                    "hover",
                    "hover-state",
                    serde_json::json!({"state": "need_auth"}),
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

        let mut res = match tokio::time::timeout(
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
