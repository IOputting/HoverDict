//! Application controller — GUI-agnostic business operations shared by UI views and flows.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::core::cache::PENDING_SELECTION_TTL;
use crate::core::config::{AppConfig, ServiceConfig};
use crate::core::lang::{detect_language, lang_label, resolve_target_language};
use crate::core::text::{
    is_single_word_query, remove_pdf_line_breaks, split_code_identifier, truncate_chars,
};
use crate::core::updater::{CheckUpdateResult, UpdateStatus};
use crate::core::vocab::{HistoryEntry, VocabEntry};
use crate::flows::run_ocr_flow;
use crate::platform::clipboard::write_clipboard;
use crate::platform::hotkeys::{
    check_hotkey_conflicts, notify_listener_config_changed, set_hotkey_recording as set_hk_rec,
    sync_gnome_hotkeys,
};
use crate::platform::tts::speak_toggle;
use crate::platform::{desktop_env, send_notification, sync_autostart};
use crate::services::{
    builtin_service_catalog, resolve_service_icon, FetchedIcon, ServiceEngine, ServiceMeta,
    TranslationResult,
};
use crate::state::{
    LogInfo, QueryMeta, SaveConfigResponse, SecretStatus, ServiceCardInit, ThemeInfo,
    MAX_RAW_SELECTION_CHARS, MAX_SELECTION_CHARS,
};
use crate::ui_host::{resolve_dark, AppContext, UiEvent, WindowId};

pub fn get_config(ctx: &AppContext) -> AppConfig {
    (*ctx.state.config_snapshot()).clone()
}

pub fn is_config_write_blocked() -> bool {
    crate::core::config::is_config_write_blocked()
}

pub fn clear_service_undecryptable(service_id: &str) -> SecretStatus {
    crate::core::secrets::clear_undecryptable(service_id);
    get_secret_status()
}

pub fn get_secret_status() -> SecretStatus {
    SecretStatus {
        backend: crate::core::secrets::storage_backend_name().to_string(),
        undecryptable_services: crate::core::secrets::undecryptable_service_ids(),
    }
}

pub fn get_service_catalog() -> Vec<ServiceMeta> {
    builtin_service_catalog()
}

pub fn resolve_service_icons(ctx: &AppContext) -> HashMap<String, String> {
    let cfg = ctx.state.config_snapshot();
    cfg.services
        .iter()
        .map(|(sid, scfg)| (sid.clone(), resolve_service_icon(sid, scfg)))
        .collect()
}

pub async fn save_config(
    ctx: &Arc<AppContext>,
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
            return Err(
                "自定义代理地址格式无效，请检查协议与端口（如 http://127.0.0.1:7890）".into(),
            );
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

    let _save_guard = ctx.state.config_save_lock.lock().await;

    let live_tok = ctx.state.capturer.restore_token();
    let (prev_cfg, cfg_to_persist) = ctx.state.replace_config(|cfg| {
        if !live_tok.is_empty() {
            new_cfg.screencast_restore_token = live_tok;
        } else if new_cfg.screencast_restore_token.is_empty() {
            new_cfg.screencast_restore_token = cfg.screencast_restore_token.clone();
        }
        new_cfg.window_geometry = cfg.window_geometry.clone();
        new_cfg
    });
    let proxy_changed = prev_cfg.proxy_mode != cfg_to_persist.proxy_mode
        || prev_cfg.proxy_url != cfg_to_persist.proxy_url;
    let theme_changed = prev_cfg.theme != cfg_to_persist.theme
        || prev_cfg.font_size != cfg_to_persist.font_size;
    let theme_info = ThemeInfo {
        dark: resolve_dark(&cfg_to_persist),
        font_size: cfg_to_persist.font_size,
    };

    let exe_path = ctx.state.exe_path.clone();
    let keep_hover = cfg_to_persist.enable_hover_lookup;
    let keep_pop = cfg_to_persist.selection_popup_enabled();
    #[cfg(target_os = "macos")]
    let old_start = (prev_cfg.auto_start, prev_cfg.start_hidden);
    let cfg_for_disk = Arc::clone(&cfg_to_persist);
    let save_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        #[cfg(target_os = "macos")]
        let update_agent = cfg_for_disk.auto_start || old_start.0;
        #[cfg(target_os = "macos")]
        if update_agent {
            sync_autostart(cfg_for_disk.auto_start, &exe_path, cfg_for_disk.start_hidden)?;
        }
        if let Err(e) = cfg_for_disk.save() {
            #[cfg(target_os = "macos")]
            if update_agent {
                sync_autostart(old_start.0, &exe_path, old_start.1)
                    .map_err(|rollback| format!("保存失败 {e}，启动项回滚失败 {rollback}"))?;
            }
            return Err(format!("保存配置文件失败: {e}"));
        }
        #[cfg(target_os = "linux")]
        if desktop_env() == "gnome" {
            let empty = HashMap::new();
            let hk_for_gnome = if crate::platform::hotkeys::has_evdev_access() {
                &empty
            } else {
                &cfg_for_disk.effective_hotkeys()
            };
            let _ = sync_gnome_hotkeys(hk_for_gnome, &exe_path);
        }
        #[cfg(not(target_os = "linux"))]
        if desktop_env() == "gnome" {
            let _ = sync_gnome_hotkeys(&cfg_for_disk.effective_hotkeys(), &exe_path);
        }
        #[cfg(not(target_os = "macos"))]
        sync_autostart(
            cfg_for_disk.auto_start,
            &exe_path,
            cfg_for_disk.start_hidden,
        );
        Ok(())
    })
    .await
    .map_err(|e| format!("保存配置线程异常: {e}"))?;
    if let Err(e) = save_res {
        ctx.state.replace_config(|_| (*prev_cfg).clone());
        return Err(e);
    }

    ctx.state.sync_listener_config(&cfg_to_persist);
    if prev_cfg.enable_hover_lookup != cfg_to_persist.enable_hover_lookup
        || prev_cfg.hover_lookup_modifier != cfg_to_persist.hover_lookup_modifier
    {
        ctx.state.hover.clear_free_restore();
    }
    notify_listener_config_changed();
    crate::core::log::set_enabled(cfg_to_persist.enable_debug_log);

    crate::flows::reset_overlay_service_stats();

    if proxy_changed {
        let eng = ctx.state.engine.clone();
        let pm = cfg_to_persist.proxy_mode.clone();
        let pu = cfg_to_persist.proxy_url.clone();
        let _ = tokio::task::spawn_blocking(move || {
            eng.update_proxy(&pm, &pu);
            eng.clear_cache();
        })
        .await;
    }

    if !keep_hover {
        ctx.destroy_window(WindowId::Hover);
    }
    if !keep_pop {
        ctx.destroy_window(WindowId::Pop);
    }

    if theme_changed {
        ctx.ui.emit(UiEvent::ThemeChanged(theme_info));
    }
    Ok(SaveConfigResponse {
        ok: true,
        conflicts: Vec::new(),
    })
}

pub async fn test_service(
    ctx: &AppContext,
    service_id: String,
    scfg: ServiceConfig,
) -> TranslationResult {
    let mut cfg = (*ctx.state.config_snapshot()).clone();
    cfg.services.insert(service_id.clone(), scfg);
    ctx.state
        .engine
        .translate_one(0, &service_id, &cfg, "hello", "en", "zh-CN", true, |_| {})
        .await
}

struct ServiceTaskGuard {
    state: Arc<crate::state::AppState>,
    sid: String,
    attempt_id: u64,
}

impl Drop for ServiceTaskGuard {
    fn drop(&mut self) {
        self.state.mini.finish_service_task(&self.sid, self.attempt_id);
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_service_translation(
    ctx: Arc<AppContext>,
    engine: Arc<ServiceEngine>,
    cfg: Arc<AppConfig>,
    query_id: u64,
    attempt_id: u64,
    sid: String,
    txt: String,
    from_lang: String,
    to_lang: String,
    bypass_cache: bool,
) -> tokio::task::JoinHandle<()> {
    crate::runtime::spawn(async move {
        let _guard = ServiceTaskGuard {
            state: Arc::clone(&ctx.state),
            sid: sid.clone(),
            attempt_id,
        };
        let mut res = engine
            .translate_one(
                query_id,
                &sid,
                &cfg,
                &txt,
                &from_lang,
                &to_lang,
                bypass_cache,
                |partial| {
                    let mut p = partial.clone();
                    p.attempt_id = attempt_id;
                    ctx.ui.emit(UiEvent::TranslateResult(p));
                },
            )
            .await;
        res.attempt_id = attempt_id;
        ctx.ui.emit(UiEvent::TranslateResult(res));
    })
}

pub fn start_translate(
    ctx: &Arc<AppContext>,
    text: String,
    from_lang: String,
    to_lang: String,
    bypass_cache: bool,
) -> Result<QueryMeta, String> {
    let trimmed = text.trim();
    let original_chars = trimmed.chars().count();
    let truncated = original_chars > MAX_SELECTION_CHARS;
    let mut cleaned = truncate_chars(trimmed, MAX_SELECTION_CHARS);
    if cleaned.is_empty() {
        return Err("empty".into());
    }
    let translated_chars = cleaned.chars().count();
    let cfg = ctx.state.config_snapshot();
    if cfg.auto_remove_line_breaks && cleaned.contains('\n') {
        cleaned = remove_pdf_line_breaks(&cleaned);
    }
    if cfg.auto_split_code_identifier {
        if let Some(split) = split_code_identifier(&cleaned) {
            cleaned = split;
        }
    }

    ctx.state.mini.abort_query_tasks();

    let query_id = ctx.state.mini.query_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let detected = if from_lang == "auto" || from_lang.is_empty() {
        detect_language(&cleaned).to_string()
    } else {
        from_lang.clone()
    };
    let resolved_to = resolve_target_language(&detected, &to_lang);

    let is_word = is_single_word_query(&cleaned);
    let filtered_ids = crate::services::select_mini_services(&cfg, is_word);

    let services_init: Vec<ServiceCardInit> = filtered_ids
        .iter()
        .map(|id| {
            let scfg = cfg.services.get(id).cloned().unwrap_or_default();
            let attempt_id = if scfg.auto_translate {
                ctx.state.mini.next_attempt_id()
            } else {
                0
            };
            ServiceCardInit {
                service_id: id.clone(),
                service_name: if scfg.name.is_empty() {
                    id.clone()
                } else {
                    scfg.name.clone()
                },
                icon: resolve_service_icon(id, &scfg),
                auto_translate: scfg.auto_translate,
                attempt_id,
            }
        })
        .collect();

    for init in &services_init {
        if !init.auto_translate {
            continue;
        }
        let handle = spawn_service_translation(
            Arc::clone(ctx),
            ctx.state.engine.clone(),
            cfg.clone(),
            query_id,
            init.attempt_id,
            init.service_id.clone(),
            cleaned.clone(),
            from_lang.clone(),
            resolved_to.clone(),
            bypass_cache,
        );
        ctx.state.mini.replace_service_task(
            query_id,
            init.attempt_id,
            init.service_id.clone(),
            handle,
        );
    }

    Ok(QueryMeta {
        query_id,
        query_text: cleaned,
        original_chars,
        translated_chars,
        truncated,
        detected_label: lang_label(&detected).into(),
        detected_lang: detected,
        target_label: lang_label(&resolved_to).into(),
        target_lang: resolved_to,
        services: services_init,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn translate_single_service(
    ctx: &Arc<AppContext>,
    query_id: u64,
    service_id: String,
    text: String,
    from_lang: String,
    to_lang: String,
    bypass_cache: bool,
) -> Result<u64, String> {
    let cleaned = truncate_chars(text.trim(), MAX_SELECTION_CHARS);
    if cleaned.is_empty() {
        return Err("empty".into());
    }
    let cfg = ctx.state.config_snapshot();
    if query_id == 0 || ctx.state.mini.query_seq.load(Ordering::SeqCst) != query_id {
        return Err("查询已过期，请重新查询".into());
    }
    // A manual-only service is valid. A missing configuration must never
    // reach the engine's default ServiceConfig fallback.
    if !cfg.services.get(&service_id).is_some_and(|service| service.enabled) {
        return Err("服务已停用或删除，请重新查询".into());
    }
    let detected = if from_lang == "auto" || from_lang.is_empty() {
        detect_language(&cleaned).to_string()
    } else {
        from_lang.clone()
    };
    let resolved_to = resolve_target_language(&detected, &to_lang);
    let attempt_id = ctx.state.mini.next_attempt_id();
    let handle = spawn_service_translation(
        Arc::clone(ctx),
        ctx.state.engine.clone(),
        cfg,
        query_id,
        attempt_id,
        service_id.clone(),
        cleaned,
        from_lang,
        resolved_to,
        bypass_cache,
    );
    ctx.state
        .mini
        .replace_service_task(query_id, attempt_id, service_id, handle);
    Ok(attempt_id)
}

/// Invalidate buffered callbacks before dropping the active card tasks.
pub fn cancel_mini_query(ctx: &AppContext) -> u64 {
    let mini = &ctx.state.mini;
    let id = mini.query_seq.fetch_add(1, Ordering::SeqCst) + 1;
    mini.abort_query_tasks();
    id
}

pub async fn copy_card_if_current(
    text: String,
    current: impl FnOnce() -> bool + Send + 'static,
) -> Option<bool> {
    tokio::task::spawn_blocking(move || current().then(|| write_clipboard(&text)))
        .await.unwrap_or(Some(false))
}

#[tokio::test]
async fn obsolete_copy_is_skipped() {
    assert_eq!(copy_card_if_current(String::new(), || false).await, None);
}

pub fn copy_text(text: String) {
    crate::runtime::spawn_blocking(move || {
        write_clipboard(&text);
    });
}

pub fn open_qr_url(url: String) {
    crate::runtime::spawn_blocking(move || {
        if let Err(e) = crate::platform::open_http_url(&url) {
            crate::core::log::warn("ocr", &format!("open_qr_url failed: {e}"));
            crate::platform::send_notification("HoverDict", &e);
        }
    });
}

pub async fn copy_text_async(text: String) -> bool {
    tokio::task::spawn_blocking(move || write_clipboard(&text))
        .await
        .unwrap_or(false)
}

pub fn speak_text(ctx: &AppContext, text: String, lang: String, audio_url: Option<String>) {
    let policy = ctx.state.config_snapshot().effective_tts_policy();
    speak_toggle(
        ctx.state.engine.http_client(),
        text,
        lang,
        audio_url,
        policy,
    );
}

pub fn trigger_ocr(ctx: &Arc<AppContext>) {
    run_ocr_flow(Arc::clone(ctx), false);
}

pub fn open_window(ctx: &AppContext, id: WindowId, query: Option<String>) {
    if let Some(q) = query {
        ctx.query_in_mini(&q);
    } else {
        ctx.ui.show_managed_window(id);
    }
}

pub fn hide_window(ctx: &AppContext, id: WindowId) {
    match id {
        WindowId::Overlay | WindowId::Settings => ctx.destroy_window(id),
        WindowId::Mini => ctx.ui.hide_mini(),
        WindowId::Hover => {
            let was_visible = ctx.ui.is_window_visible(WindowId::Hover);
            ctx.state.hover.cancel();
            if was_visible {
                ctx.maybe_stop_tts();
            }
            ctx.ui.hide_window(WindowId::Hover);
        }
        _ => ctx.ui.hide_window(id),
    }
}

pub fn set_mini_pinned(ctx: &AppContext, pinned: bool) {
    ctx.state.mini.pinned.store(pinned, Ordering::SeqCst);
}

pub fn set_overlay_pinned(ctx: &AppContext, pinned: bool) {
    ctx.state.overlay.pinned.store(pinned, Ordering::SeqCst);
}

pub fn set_overlay_has_popover(ctx: &AppContext, has_popover: bool) {
    ctx.state
        .overlay
        .has_popover
        .store(has_popover, Ordering::SeqCst);
}

pub fn refresh_last_ocr_region(ctx: &Arc<AppContext>) {
    crate::flows::refresh_last_ocr_region(Arc::clone(ctx));
}

pub fn set_hover_card_hovered(ctx: &AppContext, hovered: bool) {
    ctx.state.hover.card_hovered.store(hovered, Ordering::SeqCst);
}

pub fn set_hover_editing(ctx: &AppContext, editing: bool) {
    ctx.state.hover.editing.store(editing, Ordering::SeqCst);
}

pub fn set_hotkey_recording(recording: bool) {
    set_hk_rec(recording);
}

pub async fn list_running_apps() -> Vec<String> {
    tokio::task::spawn_blocking(crate::platform::list_running_apps)
        .await
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
pub fn finish_snip(ctx: &AppContext, session_id: u64, index: usize, rect: Option<[f64; 4]>) {
    if let Some(tx) = ctx.state.snip.take_tx_for(session_id) {
        ctx.ui.destroy_snip_windows();
        let outcome = match rect {
            Some(r) => crate::state::SnipOutcome::Selected(index, r),
            None => crate::state::SnipOutcome::Cancelled,
        };
        let _ = tx.send(outcome);
    }
}

#[cfg(target_os = "linux")]
pub fn fail_snip_open(ctx: &AppContext, session_id: u64) {
    if let Some(tx) = ctx.state.snip.take_tx_for(session_id) {
        ctx.ui.destroy_snip_windows();
        let _ = tx.send(crate::state::SnipOutcome::OpenFailed);
    }
}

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

pub fn mark_internal_click(ctx: &AppContext, label: &str) {
    ctx.state.mark_internal_click(label);
}

pub async fn pop_button_clicked(ctx: &Arc<AppContext>) {
    ctx.state.mark_internal_clicks(&["pop", "mini"]);
    let pending = ctx
        .state
        .selection
        .take_permitted(PENDING_SELECTION_TTL, &ctx.state.config_snapshot().app_blacklist);
    ctx.ui.hide_window(WindowId::Pop);

    if let Some((txt, sel_rect)) = pending {
        let query = truncate_chars(&txt, MAX_RAW_SELECTION_CHARS);
        if ctx.state.config_snapshot().selection_overlay_replace {
            crate::flows::show_selection_overlay(ctx, query, sel_rect).await;
        } else {
            ctx.query_in_mini(&query);
        }
    }
}

pub async fn fetch_service_icon(
    ctx: &AppContext,
    endpoint: String,
    name: String,
) -> Option<FetchedIcon> {
    let http = ctx.state.engine.http_client();
    crate::services::fetch_service_icon(&http, &endpoint, &name).await
}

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

pub async fn clear_log() -> Result<(), String> {
    tokio::task::spawn_blocking(crate::core::log::clear_log)
        .await
        .map_err(|e| format!("清空日志失败: {e}"))?
}

pub fn get_app_version() -> String {
    crate::core::updater::CURRENT_VERSION.to_string()
}

pub fn take_just_updated(ctx: &AppContext) -> Option<String> {
    ctx.state.take_just_updated_version()
}

pub async fn check_update(ctx: &AppContext) -> Result<CheckUpdateResult, String> {
    let http = ctx.state.engine.http_client();
    crate::core::updater::check_for_update(&http).await
}

pub async fn apply_update(ctx: &Arc<AppContext>) -> Result<UpdateStatus, String> {
    let http = ctx.state.engine.http_client();
    let res = crate::core::updater::download_and_apply_update(&http, true).await?;
    if res.status == "updating" {
        let ctx_c = Arc::clone(ctx);
        crate::runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            ctx_c.shutdown_and_quit();
        });
    }
    Ok(res)
}

pub async fn authorize_screencast(ctx: &AppContext) -> Result<bool, String> {
    hide_window(ctx, WindowId::Hover);
    ctx.state.capturer.clear_restore_token();
    if !ctx.state.config_snapshot().screencast_restore_token.is_empty() {
        ctx.state.update_config(|c| c.screencast_restore_token.clear());
        let _ = ctx.state.persist_current_config_serialized().await;
    }
    match ctx.state.capturer.start_portal_session().await {
        Ok(token) => {
            if !token.is_empty() {
                ctx.state
                    .update_config(|c| c.screencast_restore_token = token);
                let _ = ctx.state.persist_current_config_serialized().await;
            }
            ctx.state.capturer.release_if_restorable().await;
            send_notification("HoverDict", "静默截屏授权成功，悬浮取词已就绪");
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

pub fn hover_lookup_word(ctx: &Arc<AppContext>, word: String) {
    crate::flows::handle_hover_manual_lookup(Arc::clone(ctx), word);
}

pub async fn get_vocab() -> Vec<VocabEntry> {
    tokio::task::spawn_blocking(crate::core::vocab::list_vocab)
        .await
        .unwrap_or_default()
}

pub async fn is_vocab_saved(word: String) -> bool {
    tokio::task::spawn_blocking(move || crate::core::vocab::is_saved(&word))
        .await
        .unwrap_or(false)
}

pub async fn add_vocab_if_missing(
    ctx: &AppContext,
    word: String,
    phonetic: String,
    meaning: String,
    lang: String,
    tags: Option<Vec<String>>,
) -> bool {
    let added = tokio::task::spawn_blocking(move || {
        crate::core::vocab::add_vocab_if_missing(
            &word,
            &phonetic,
            &meaning,
            &lang,
            tags.unwrap_or_default(),
        )
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false);
    if added {
        ctx.ui.emit(UiEvent::VocabUpdated);
    }
    added
}

pub async fn toggle_vocab(
    ctx: &AppContext,
    word: String,
    phonetic: String,
    meaning: String,
    lang: String,
    tags: Option<Vec<String>>,
) -> bool {
    let key = word.clone();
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
    .map_err(|e| format!("保存生词本失败：{e}")).and_then(|r| r);
    match saved {
        Ok(saved) => { ctx.ui.emit(UiEvent::VocabUpdated); saved }
        Err(message) => {
            ctx.ui.emit(UiEvent::ShowToast { message, active: false });
            is_vocab_saved(key).await
        }
    }
}

pub async fn delete_vocab(ctx: &AppContext, word: String) -> bool {
    let res = tokio::task::spawn_blocking(move || crate::core::vocab::delete_vocab(&word))
        .await
        .map_err(|e| format!("删除失败：{e}"))
        .and_then(|r| r);
    match res {
        Ok(true) => {
            ctx.ui.emit(UiEvent::VocabUpdated);
            true
        }
        Ok(false) => false,
        Err(message) => {
            ctx.ui.emit(UiEvent::ShowToast {
                message,
                active: false,
            });
            false
        }
    }
}

pub async fn bump_vocab_review(ctx: &AppContext, word: String) -> Option<(u32, u64)> {
    let res = tokio::task::spawn_blocking(move || crate::core::vocab::bump_review(&word))
        .await
        .map_err(|e| format!("复习记录保存失败：{e}"))
        .and_then(|r| r);
    match res {
        Ok(updated) => updated,
        Err(message) => {
            ctx.ui.emit(UiEvent::ShowToast {
                message,
                active: false,
            });
            None
        }
    }
}

pub async fn export_vocab(format: String) -> String {
    tokio::task::spawn_blocking(move || crate::core::vocab::export_vocab(&format))
        .await
        .unwrap_or_default()
}

pub async fn get_query_history() -> Vec<HistoryEntry> {
    tokio::task::spawn_blocking(crate::core::vocab::list_history)
        .await
        .unwrap_or_default()
}

pub use crate::core::vocab::history_epoch;

pub async fn record_query_history(ctx: &AppContext, text: String, summary: String, lang: String, epoch: u64) {
    let _ = tokio::task::spawn_blocking(move || {
        crate::core::vocab::record_history(&text, &summary, &lang, epoch);
    })
    .await;
    ctx.ui.emit(UiEvent::HistoryUpdated);
}

pub async fn clear_query_history(ctx: &AppContext) -> Result<(), String> {
    let res = tokio::task::spawn_blocking(crate::core::vocab::clear_history)
        .await
        .map_err(|e| format!("清空历史线程异常: {e}"))?;
    if res.is_ok() {
        ctx.ui.emit(UiEvent::HistoryCleared);
    }
    res
}

pub fn get_ocr_storage_status() -> crate::platform::ocr::ppocr::OcrStorageStatus {
    crate::platform::ocr::ppocr::get_storage_status()
}

pub async fn download_ocr_component(
    ctx: &AppContext,
    component_id: String,
    mirror: String,
) -> Result<String, String> {
    let http = ctx.state.engine.http_client();
    crate::platform::ocr::ppocr::download_component(&http, &component_id, &mirror).await
}

pub fn cancel_ocr_download(component_id: String) {
    if component_id.is_empty() {
        crate::platform::ocr::ppocr::cancel_active_download();
    } else {
        crate::platform::ocr::ppocr::cancel_component_download(&component_id);
    }
}

pub async fn delete_ocr_component(component_id: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || crate::platform::ocr::ppocr::delete_component(&component_id))
        .await
        .map_err(|e| format!("清理线程异常: {e}"))?
}

pub async fn delete_all_ppocr(ctx: &AppContext) -> Result<String, String> {
    let msg = tokio::task::spawn_blocking(crate::platform::ocr::ppocr::delete_all_ppocr)
        .await
        .map_err(|e| format!("清理线程异常: {e}"))??;
    // Automatically reset all scenario OCR routes back to system default after full removal.
    let _save_guard = ctx.state.config_save_lock.lock().await;
    let (_prev, next) = ctx.state.replace_config(|cfg| {
        let mut updated = cfg.clone();
        updated.ocr.formula_overlay = "off".into();
        updated.ocr.formula_snip = "off".into();
        updated.ocr.overlay.engine = crate::core::config::OCR_ENGINE_SYSTEM.into();
        updated.ocr.snip_text.engine = crate::core::config::OCR_ENGINE_SYSTEM.into();
        updated.ocr.hover.engine = crate::core::config::OCR_ENGINE_SYSTEM.into();
        updated
    });
    tokio::task::spawn_blocking(move || next.save()).await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("组件已清理，但设置保存失败: {e}"))?;
    Ok(msg)
}

pub fn unload_ppocr_sessions() {
    crate::platform::ocr::ppocr::unload_all_sessions();
}
