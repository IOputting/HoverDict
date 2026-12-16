use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, PhysicalSize, State};

use crate::core::cache::PENDING_SELECTION_TTL;
use crate::core::config::{AppConfig, ServiceConfig};
use crate::core::lang::{detect_language, lang_label, resolve_target_language};
use crate::core::sync::LockExt;
use crate::core::text::{
    is_single_word_query, remove_pdf_line_breaks, split_code_identifier, truncate_chars,
};
use crate::flows::run_ocr_flow;
use crate::platform::clipboard::write_clipboard;
use crate::platform::hotkeys::{
    check_hotkey_conflicts, notify_listener_config_changed, set_hotkey_recording as set_hk_rec,
    sync_gnome_hotkeys,
};
use crate::platform::tts::speak_toggle;
use crate::platform::{desktop_env, send_notification, sync_autostart};
use crate::services::{
    builtin_service_catalog, resolve_service_icon, FetchedIcon, ServiceMeta, TranslationResult,
};
use crate::state::{
    AppState, LogInfo, PendingSelection, QueryMeta, SaveConfigResponse, SecretStatus,
    ServiceCardInit, ThemeInfo, MAX_SELECTION_CHARS,
};
use crate::window::{hide_mini, maybe_stop_tts, query_in_mini, resolve_dark, show_managed_window};

#[tauri::command]
pub fn get_theme(state: State<'_, AppState>) -> ThemeInfo {
    let cfg = state.config.lock_safe();
    ThemeInfo {
        dark: resolve_dark(&cfg),
        font_size: cfg.font_size,
        theme_mode: cfg.theme.clone(),
    }
}

#[tauri::command]
pub fn get_config(state: State<'_, AppState>) -> AppConfig {
    (*state.config_snapshot()).clone()
}

#[tauri::command]
pub fn get_secret_status() -> SecretStatus {
    SecretStatus {
        backend: crate::core::secrets::storage_backend_name().to_string(),
        undecryptable_services: crate::core::secrets::undecryptable_service_ids(),
    }
}

#[tauri::command]
pub async fn clear_service_api_key(
    state: State<'_, AppState>,
    service_id: String,
) -> Result<SecretStatus, String> {
    crate::core::secrets::clear_undecryptable(&service_id);
    let cfg_to_persist = state.update_config(|cfg| {
        if let Some(svc) = cfg.services.get_mut(&service_id) {
            svc.api_key.clear();
        }
    });
    tokio::task::spawn_blocking(move || {
        cfg_to_persist
            .save()
            .map_err(|e| format!("保存配置文件失败: {e}"))
    })
    .await
    .map_err(|e| format!("保存配置线程异常: {e}"))??;
    Ok(get_secret_status())
}

#[tauri::command]
pub fn get_service_catalog() -> Vec<ServiceMeta> {
    builtin_service_catalog()
}

#[tauri::command]
pub fn resolve_service_icons(state: State<'_, AppState>) -> HashMap<String, String> {
    let cfg = state.config.lock_safe();
    cfg.services
        .iter()
        .map(|(sid, scfg)| (sid.clone(), resolve_service_icon(sid, scfg)))
        .collect()
}

#[tauri::command]
pub async fn save_config(
    app: AppHandle,
    state: State<'_, AppState>,
    mut new_cfg: AppConfig,
) -> Result<SaveConfigResponse, String> {
    new_cfg.normalize();
    if new_cfg.proxy_mode == "custom" {
        let raw = new_cfg.proxy_url.trim();
        if raw.is_empty() {
            return Err("自定义代理地址不能为空".into());
        }
        let norm = if raw.contains("://") {
            raw.to_string()
        } else {
            format!("http://{raw}")
        };
        if reqwest::Proxy::all(&norm).is_err() {
            return Err("自定义代理地址格式无效，请检查协议与端口（如 http://127.0.0.1:7890）".into());
        }
    }
    let effective_hk = new_cfg.effective_hotkeys();
    let conflicts = check_hotkey_conflicts(&effective_hk);
    if !conflicts.is_empty() {
        return Ok(SaveConfigResponse {
            ok: false,
            conflicts,
        });
    }

    let (proxy_changed, theme_info, cfg_to_persist) = {
        let live_tok = state.capturer.restore_token();
        let mut cfg = state.config.lock_safe();
        if !live_tok.is_empty() {
            new_cfg.screencast_restore_token = live_tok;
        } else if new_cfg.screencast_restore_token.is_empty() {
            new_cfg.screencast_restore_token = cfg.screencast_restore_token.clone();
        }
        new_cfg.window_geometry = cfg.window_geometry.clone();
        let proxy_changed = cfg.proxy_mode != new_cfg.proxy_mode || cfg.proxy_url != new_cfg.proxy_url;
        let theme_info = ThemeInfo {
            dark: resolve_dark(&new_cfg),
            font_size: new_cfg.font_size,
            theme_mode: new_cfg.theme.clone(),
        };
        let cfg_to_persist = std::sync::Arc::new(new_cfg);
        *cfg = std::sync::Arc::clone(&cfg_to_persist);
        (proxy_changed, theme_info, cfg_to_persist)
    };

    {
        let mut lc = state.listener_cfg.lock_safe();
        lc.hotkeys = effective_hk.clone();
        lc.enable_mouse_selection =
            cfg_to_persist.selection_popup_enabled() || cfg_to_persist.selection_hotkey_enabled();
        lc.enable_hover_lookup = cfg_to_persist.enable_hover_lookup;
        lc.hover_modifier = cfg_to_persist.hover_lookup_modifier.clone();
        lc.hover_delay_ms = cfg_to_persist.hover_lookup_delay_ms;
    }
    notify_listener_config_changed();
    crate::core::log::set_enabled(cfg_to_persist.enable_debug_log);

    let exe_path = state.exe_path.clone();
    if proxy_changed {
        let eng = state.engine.clone();
        let pm = cfg_to_persist.proxy_mode.clone();
        let pu = cfg_to_persist.proxy_url.clone();
        let _ = tokio::task::spawn_blocking(move || {
            eng.update_proxy(&pm, &pu);
            eng.clear_cache();
        })
        .await;
    }

    let keep_hover = cfg_to_persist.enable_hover_lookup;
    let keep_pop = cfg_to_persist.selection_popup_enabled();
    let save_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        cfg_to_persist
            .save()
            .map_err(|e| format!("保存配置文件失败: {e}"))?;
        if desktop_env() == "gnome" {
            let _ = sync_gnome_hotkeys(&cfg_to_persist.effective_hotkeys(), &exe_path);
        }
        sync_autostart(
            cfg_to_persist.auto_start,
            &exe_path,
            cfg_to_persist.start_hidden,
        );
        Ok(())
    })
    .await
    .map_err(|e| format!("保存配置线程异常: {e}"))?;
    save_res?;

    if !keep_hover {
        crate::window::destroy_window(&app, "hover");
    }
    if !keep_pop {
        crate::window::destroy_window(&app, "pop");
    }

    let _ = app.emit("theme-changed", theme_info);
    Ok(SaveConfigResponse {
        ok: true,
        conflicts: Vec::new(),
    })
}

#[tauri::command]
pub async fn test_service(
    state: State<'_, AppState>,
    service_id: String,
    scfg: ServiceConfig,
) -> Result<TranslationResult, String> {
    let mut cfg = (*state.config_snapshot()).clone();
    cfg.services.insert(service_id.clone(), scfg);
    let res = state
        .engine
        .translate_one(0, &service_id, &cfg, "hello", "en", "zh-CN", true, |_| {})
        .await;
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
fn spawn_service_translation(
    app: AppHandle,
    engine: std::sync::Arc<crate::services::ServiceEngine>,
    cfg: std::sync::Arc<AppConfig>,
    query_id: u64,
    sid: String,
    txt: String,
    from_lang: String,
    to_lang: String,
    bypass_cache: bool,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let res = engine
            .translate_one(
                query_id,
                &sid,
                &cfg,
                &txt,
                &from_lang,
                &to_lang,
                bypass_cache,
                |partial| {
                    let _ = app.emit_to("mini", "translate-result", partial.clone());
                },
            )
            .await;
        let _ = app.emit_to("mini", "translate-result", res);
    })
}

#[tauri::command]
pub async fn start_translate(
    app: AppHandle,
    state: State<'_, AppState>,
    text: String,
    from_lang: String,
    to_lang: String,
    bypass_cache: bool,
) -> Result<QueryMeta, String> {
    let mut cleaned = truncate_chars(text.trim(), MAX_SELECTION_CHARS);
    if cleaned.is_empty() {
        return Err("empty".into());
    }
    let cfg = state.config_snapshot();
    if cfg.auto_remove_line_breaks && cleaned.contains('\n') {
        cleaned = remove_pdf_line_breaks(&cleaned);
    }
    if cfg.auto_split_code_identifier {
        if let Some(split) = split_code_identifier(&cleaned) {
            cleaned = split;
        }
    }

    // Cancel any still-running translation/LLM streaming tasks from previous queries
    {
        let mut tasks = state.mini.active_query_tasks.lock_safe();
        for h in tasks.drain(..) {
            h.abort();
        }
    }

    let query_id = state.mini.query_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let detected = if from_lang == "auto" || from_lang.is_empty() {
        detect_language(&cleaned).to_string()
    } else {
        from_lang.clone()
    };
    let resolved_to = resolve_target_language(&detected, &to_lang);

    let all_enabled: Vec<String> = cfg
        .service_order
        .iter()
        .filter(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
        .cloned()
        .collect();

    let is_word = is_single_word_query(&cleaned);
    let mut filtered_ids: Vec<String> = all_enabled
        .iter()
        .filter(|id| {
            let Some(scfg) = cfg.services.get(*id) else {
                return false;
            };
            if is_word {
                scfg.query_word
            } else {
                scfg.query_sentence
            }
        })
        .cloned()
        .collect();
    if filtered_ids.is_empty() {
        filtered_ids = all_enabled;
    }

    let services_init: Vec<ServiceCardInit> = filtered_ids
        .iter()
        .map(|id| {
            let scfg = cfg.services.get(id).cloned().unwrap_or_default();
            ServiceCardInit {
                service_id: id.clone(),
                service_name: if scfg.name.is_empty() {
                    id.clone()
                } else {
                    scfg.name.clone()
                },
                icon: resolve_service_icon(id, &scfg),
                auto_translate: scfg.auto_translate,
            }
        })
        .collect();

    let mut spawned = Vec::new();
    for init in &services_init {
        if !init.auto_translate {
            continue;
        }
        spawned.push(spawn_service_translation(
            app.clone(),
            state.engine.clone(),
            cfg.clone(),
            query_id,
            init.service_id.clone(),
            cleaned.clone(),
            from_lang.clone(),
            resolved_to.clone(),
            bypass_cache,
        ));
    }
    state.mini.active_query_tasks.lock_safe().extend(spawned);

    Ok(QueryMeta {
        query_id,
        query_text: cleaned,
        detected_label: lang_label(&detected).into(),
        detected_lang: detected,
        target_label: lang_label(&resolved_to).into(),
        target_lang: resolved_to,
        services: services_init,
    })
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn translate_single_service(
    app: AppHandle,
    state: State<'_, AppState>,
    query_id: u64,
    service_id: String,
    text: String,
    from_lang: String,
    to_lang: String,
    bypass_cache: bool,
) -> Result<(), String> {
    let cleaned = truncate_chars(text.trim(), MAX_SELECTION_CHARS);
    if cleaned.is_empty() {
        return Err("empty".into());
    }
    let cfg = state.config_snapshot();
    let detected = if from_lang == "auto" || from_lang.is_empty() {
        detect_language(&cleaned).to_string()
    } else {
        from_lang.clone()
    };
    let resolved_to = resolve_target_language(&detected, &to_lang);
    let handle = spawn_service_translation(
        app,
        state.engine.clone(),
        cfg,
        query_id,
        service_id,
        cleaned,
        from_lang,
        resolved_to,
        bypass_cache,
    );
    state.mini.active_query_tasks.lock_safe().push(handle);
    Ok(())
}

#[tauri::command]
pub async fn copy_text(text: String) {
    let _ = tokio::task::spawn_blocking(move || {
        write_clipboard(&text);
    })
    .await;
}

#[tauri::command]
pub async fn speak_text(
    state: State<'_, AppState>,
    text: String,
    lang: String,
    audio_url: Option<String>,
) -> Result<(), String> {
    speak_toggle(state.engine.http_client(), text, lang, audio_url);
    Ok(())
}

#[tauri::command]
pub fn trigger_ocr(app: AppHandle) {
    run_ocr_flow(app, false);
}

#[tauri::command]
pub async fn open_window(app: AppHandle, label: String, query: Option<String>) {
    if let Some(q) = query {
        query_in_mini(&app, &q);
    } else {
        show_managed_window(&app, &label);
    }
}

#[tauri::command]
pub async fn hide_window(app: AppHandle, label: String) {
    if label == "overlay" || label == "settings" {
        crate::window::destroy_window(&app, &label);
        return;
    }
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window(&label) {
            let state = app_c.state::<AppState>();
            if label == "mini" {
                hide_mini(&win, &state);
            } else {
                if label == "hover" {
                    state.hover.card_hovered.store(false, Ordering::SeqCst);
                    maybe_stop_tts(&state);
                }
                let _ = win.hide();
            }
        }
    });
}

#[tauri::command]
pub async fn resize_mini_height(app: AppHandle, height: u32) {
    let clamped = height.clamp(190, 660);
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window("mini") {
            let state = app_c.state::<AppState>();
            if let Ok(cur) = win.inner_size() {
                let sf = win.scale_factor().unwrap_or(1.0).max(0.5);
                let target_h = (clamped as f64 * sf).round() as u32;
                if (cur.height as i32 - target_h as i32).abs() > 12 {
                    if let Ok(mut t) = state.mini.geom_at.try_lock() {
                        *t = Instant::now();
                    }
                    let _ = win.set_size(PhysicalSize::new(cur.width, target_h));
                    // Keep bottom edge inside the current monitor's work area when growing
                    if let (Ok(pos), Ok(monitors)) =
                        (win.outer_position(), app_c.available_monitors())
                    {
                        if let Some(m) = monitors.iter().find(|m| {
                            let mp = m.position();
                            let ms = m.size();
                            pos.x >= mp.x
                                && pos.x < mp.x + ms.width as i32
                                && pos.y >= mp.y
                                && pos.y < mp.y + ms.height as i32
                        }) {
                            let wa = m.work_area();
                            let margin = (8.0 * m.scale_factor().max(0.5)).round() as i32;
                            let max_y = (wa.position.y + wa.size.height as i32
                                - target_h as i32
                                - margin)
                                .max(wa.position.y + margin);
                            if pos.y > max_y {
                                let _ = win.set_position(tauri::PhysicalPosition::new(pos.x, max_y));
                            }
                        }
                    }
                }
            }
        }
    });
}

#[tauri::command]
pub async fn resize_hover_height(app: AppHandle, height: u32) {
    let clamped = height.clamp(56, 320);
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_c.get_webview_window("hover") {
            let _ = win.set_size(tauri::LogicalSize::new(320.0, clamped as f64));
            #[cfg(target_os = "linux")]
            if let Ok(gtk_win) = win.gtk_window() {
                use gtk::prelude::GtkWindowExt;
                gtk_win.resize(320, clamped as i32);
            }
            // Keep bottom edge inside the current monitor's work area when the hover card expands
            if let (Ok(pos), Ok(monitors)) = (win.outer_position(), app_c.available_monitors()) {
                if let Some(m) = monitors.iter().find(|m| {
                    let mp = m.position();
                    let ms = m.size();
                    pos.x >= mp.x
                        && pos.x < mp.x + ms.width as i32
                        && pos.y >= mp.y
                        && pos.y < mp.y + ms.height as i32
                }) {
                    let wa = m.work_area();
                    let sf = m.scale_factor().max(0.5);
                    let target_h = (clamped as f64 * sf).round() as i32;
                    let margin = (8.0 * sf).round() as i32;
                    let max_y = (wa.position.y + wa.size.height as i32 - target_h - margin)
                        .max(wa.position.y + margin);
                    if pos.y > max_y {
                        let _ = win.set_position(tauri::PhysicalPosition::new(pos.x, max_y));
                        #[cfg(target_os = "linux")]
                        if let Ok(gtk_win) = win.gtk_window() {
                            use gtk::prelude::GtkWindowExt;
                            let (lx, ly, _, _) = crate::window::phys_to_gdk_logical(
                                &app_c,
                                pos.x,
                                max_y,
                                (320.0 * sf).round() as i32,
                                target_h,
                            );
                            gtk_win.move_(lx, ly);
                        }
                    }
                }
            }
        }
    });
}

#[tauri::command]
pub fn set_mini_pinned(state: State<'_, AppState>, pinned: bool) {
    state.mini.pinned.store(pinned, Ordering::SeqCst);
}

#[tauri::command]
pub fn set_overlay_pinned(state: State<'_, AppState>, pinned: bool) {
    state.overlay.pinned.store(pinned, Ordering::SeqCst);
}

#[tauri::command]
pub fn set_hover_card_hovered(state: State<'_, AppState>, hovered: bool) {
    state.hover.card_hovered.store(hovered, Ordering::SeqCst);
}

#[tauri::command]
pub fn set_hotkey_recording(recording: bool) {
    set_hk_rec(recording);
}

#[tauri::command]
pub async fn list_running_apps() -> Vec<String> {
    tokio::task::spawn_blocking(crate::platform::list_running_apps)
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn get_snip_image(
    state: State<'_, AppState>,
    index: Option<usize>,
) -> Result<String, String> {
    let idx = index.unwrap_or(0);
    Ok(state
        .snip
        .data_urls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(idx)
        .cloned()
        .unwrap_or_default())
}

#[tauri::command]
pub async fn show_snip_window(
    app: AppHandle,
    state: State<'_, AppState>,
    label: Option<String>,
) -> Result<(), String> {
    let lbl = label.unwrap_or_else(|| "snip-0".into());
    let geom = state
        .snip
        .geoms
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&lbl)
        .copied();
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = app_c.get_webview_window(&lbl) {
            #[cfg(target_os = "linux")]
            {
                crate::flows::present_snip_window(&w, geom);
            }
            #[cfg(not(target_os = "linux"))]
            {
                if let Some(g) = geom {
                    let _ = w.set_position(tauri::PhysicalPosition::new(g.x, g.y));
                    let _ = w.set_size(PhysicalSize::new(g.w.max(320) as u32, g.h.max(200) as u32));
                }
                let _ = w.show();
                let _ = w.set_fullscreen(true);
                if geom.map(|g| g.has_cursor).unwrap_or(false) {
                    let _ = w.set_focus();
                }
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn finish_snip(
    app: AppHandle,
    state: State<'_, AppState>,
    index: Option<usize>,
    rect: Option<[f64; 4]>,
) -> Result<(), String> {
    let idx = index.unwrap_or(0);
    if let Some(tx) = state
        .snip
        .tx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        let _ = tx.send(rect.map(|r| (idx, r)));
    }
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        let labels: Vec<String> = app_c
            .webview_windows()
            .keys()
            .filter(|k| k.starts_with("snip"))
            .cloned()
            .collect();
        for lbl in labels {
            if let Some(w) = app_c.get_webview_window(&lbl) {
                let _ = w.destroy();
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub fn can_reauth_screencast() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::platform::is_wayland()
            && !matches!(desktop_env().as_str(), "sway" | "hyprland")
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[tauri::command]
pub fn mark_internal_click(state: State<'_, AppState>, label: String) {
    if let Ok(mut map) = state.internal_clicks.try_lock() {
        map.insert(label, Instant::now());
    }
}

#[tauri::command]
pub async fn pop_button_clicked(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    {
        let now = Instant::now();
        let mut clicks = state.internal_clicks.lock_safe();
        clicks.insert("pop".into(), now);
        clicks.insert("mini".into(), now);
    }
    let pending = std::mem::replace(
        &mut *state.selection.pending.lock_safe(),
        PendingSelection::None,
    );
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = app_c.get_webview_window("pop") {
            let _ = w.hide();
        }
    });

    let (txt, sel_rect) = match pending {
        PendingSelection::None => (String::new(), None),
        PendingSelection::Ready { text, at, rect } => {
            if at.elapsed() < PENDING_SELECTION_TTL {
                (text, rect)
            } else {
                (String::new(), None)
            }
        }
    };

    if !txt.is_empty() {
        #[cfg(not(target_os = "linux"))]
        state.selection.last_primary_text.lock_safe().clear();
        let query = truncate_chars(&txt, MAX_SELECTION_CHARS);
        #[cfg(target_os = "linux")]
        {
            *state.selection.last_primary_text.lock_safe() = query.clone();
        }
        if state.config.lock_safe().selection_overlay_replace {
            crate::flows::show_selection_overlay(&app, query, sel_rect).await;
        } else {
            query_in_mini(&app, &query);
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn fetch_service_icon(
    state: State<'_, AppState>,
    endpoint: String,
    name: String,
) -> Result<Option<FetchedIcon>, String> {
    let http = state.engine.http_client();
    Ok(crate::services::fetch_service_icon(&http, &endpoint, &name).await)
}

#[tauri::command]
pub async fn get_log_info() -> LogInfo {
    tokio::task::spawn_blocking(|| {
        let path = crate::core::log::log_path();
        let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        LogInfo {
            path: path.to_string_lossy().to_string(),
            size_bytes,
        }
    })
    .await
    .unwrap_or_else(|_| LogInfo {
        path: String::new(),
        size_bytes: 0,
    })
}

#[tauri::command]
pub async fn clear_log() -> Result<(), String> {
    tokio::task::spawn_blocking(crate::core::log::clear_log)
        .await
        .map_err(|e| format!("清空日志失败: {e}"))?
}

#[tauri::command]
pub fn get_app_version() -> String {
    crate::core::updater::CURRENT_VERSION.to_string()
}

#[tauri::command]
pub fn take_just_updated(state: State<'_, AppState>) -> Option<String> {
    state.just_updated_version.lock_safe().take()
}

#[tauri::command]
pub async fn check_update(
    state: State<'_, AppState>,
) -> Result<crate::core::updater::CheckUpdateResult, String> {
    let http = state.engine.http_client();
    crate::core::updater::check_for_update(&http).await
}

#[tauri::command]
pub async fn apply_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::core::updater::UpdateStatus, String> {
    let http = state.engine.http_client();
    let res = crate::core::updater::download_and_apply_update(&http, true).await?;
    if res.status == "updating" {
        let app_c = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            crate::core::cache::flush_hover_word_cache();
            crate::core::vocab::flush_pending_writes();
            app_c.state::<AppState>().capturer.stop();
            let _ = std::fs::remove_file(crate::core::config::runtime_socket_path());
            app_c.exit(0);
        });
    }
    Ok(res)
}

#[tauri::command]
pub async fn authorize_screencast(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    if let Some(w) = app.get_webview_window("hover") {
        let _ = w.hide();
    }
    // Always clear any stale single-monitor restore_token before interactive authorization
    // so GNOME/KDE opens the monitor picker and lets the user select all monitors.
    state.capturer.clear_restore_token();
    let cleared_cfg = if !state.config_snapshot().screencast_restore_token.is_empty() {
        Some(state.update_config(|c| c.screencast_restore_token.clear()))
    } else {
        None
    };
    if let Some(c) = cleared_cfg {
        let _ = tokio::task::spawn_blocking(move || c.save()).await;
    }
    match state.capturer.start_portal_session().await {
        Ok(token) => {
            if !token.is_empty() {
                let saved_cfg = state.update_config(|c| c.screencast_restore_token = token);
                let _ = tokio::task::spawn_blocking(move || saved_cfg.save()).await;
            }
            // Immediately release the portal stream after obtaining the restore token
            // so GNOME/KDE doesn't keep the screen-sharing indicator active while idle.
            state.capturer.release_if_restorable().await;
            send_notification("HoverDict", "静默截屏授权成功，悬浮取词已就绪");
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

#[tauri::command]
pub fn hover_lookup_word(app: AppHandle, word: String) {
    crate::flows::handle_hover_manual_lookup(app, word);
}

#[tauri::command]
pub async fn get_vocab() -> Vec<crate::core::vocab::VocabEntry> {
    tokio::task::spawn_blocking(crate::core::vocab::list_vocab)
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn is_vocab_saved(word: String) -> bool {
    tokio::task::spawn_blocking(move || crate::core::vocab::is_saved(&word))
        .await
        .unwrap_or(false)
}

#[tauri::command]
pub async fn toggle_vocab(
    app: AppHandle,
    word: String,
    phonetic: String,
    meaning: String,
    lang: String,
    tags: Option<Vec<String>>,
) -> bool {
    let saved = tokio::task::spawn_blocking(move || {
        crate::core::vocab::toggle_vocab(
            &word,
            &phonetic,
            &meaning,
            &lang,
            tags.unwrap_or_default(),
        )
    })
    .await
    .unwrap_or(false);
    let _ = app.emit("vocab-updated", ());
    saved
}

#[tauri::command]
pub async fn delete_vocab(app: AppHandle, word: String) -> Vec<crate::core::vocab::VocabEntry> {
    let list = tokio::task::spawn_blocking(move || crate::core::vocab::delete_vocab(&word))
        .await
        .unwrap_or_default();
    let _ = app.emit("vocab-updated", ());
    list
}

#[tauri::command]
pub async fn bump_vocab_review(app: AppHandle, word: String) -> Vec<crate::core::vocab::VocabEntry> {
    let list = tokio::task::spawn_blocking(move || crate::core::vocab::bump_review(&word))
        .await
        .unwrap_or_default();
    let _ = app.emit("vocab-updated", ());
    list
}

#[tauri::command]
pub async fn export_vocab(format: String) -> String {
    tokio::task::spawn_blocking(move || crate::core::vocab::export_vocab(&format))
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn get_query_history() -> Vec<crate::core::vocab::HistoryEntry> {
    tokio::task::spawn_blocking(crate::core::vocab::list_history)
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn record_query_history(app: AppHandle, text: String, summary: String, lang: String) {
    let _ = tokio::task::spawn_blocking(move || {
        crate::core::vocab::record_history(&text, &summary, &lang);
    })
    .await;
    let _ = app.emit("history-updated", ());
}

#[tauri::command]
pub async fn clear_query_history(app: AppHandle) {
    let _ = tokio::task::spawn_blocking(crate::core::vocab::clear_history).await;
    let _ = app.emit("history-updated", ());
}

#[tauri::command]
pub fn get_hover_snapshot(state: State<'_, AppState>) -> Option<serde_json::Value> {
    state.hover.latest_state.lock_safe().clone()
}

#[tauri::command]
pub fn get_overlay_snapshot(state: State<'_, AppState>) -> crate::state::OverlaySnapshot {
    crate::state::OverlaySnapshot {
        state: state.overlay.latest_state.lock_safe().clone(),
        updates: state.overlay.latest_blocks.lock_safe().clone(),
    }
}
