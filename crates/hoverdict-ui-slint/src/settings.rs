//! Controller for the 7-tab Settings & Vocab/Flashcard window (`SettingsWindow`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoverdict_core::controller;
use hoverdict_core::core::config::{
    AppConfig, ServiceConfig, OCR_ENGINE_PPOCR_V6, OCR_ENGINE_SYSTEM, PPOCR_DET_SMALL,
    PPOCR_DET_TINY, PPOCR_REC_SMALL, PPOCR_REC_TINY,
};
use hoverdict_core::core::vocab::{HistoryEntry, VocabEntry};
use hoverdict_core::services::ServiceMeta;
use hoverdict_core::ui_host::{AppContext, WindowId};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::icons::load_service_icon;
use crate::{
    BlacklistRow, HistoryRowItem, MiniRouteItem, OcrComponentItem, RouteConcurrentItem,
    SettingsServiceItem, SettingsWindow, VocabRowItem,
};

#[derive(Default)]
struct ReviewState {
    queue: Vec<VocabEntry>,
    weak_set: HashSet<String>,
    total: usize,
    mastered: usize,
    again_count: usize,
    revealed: bool,
    done: bool,
}

#[derive(Default, Clone)]
struct ServiceTestState {
    req_id: u64,
    testing: bool,
    status: String,
    kind: i32,
}

struct SettingsInner {
    cfg: AppConfig,
    last_saved_hotkeys: HashMap<String, String>,
    catalog: Vec<ServiceMeta>,
    icons: HashMap<String, String>,
    undecryptable: Vec<String>,
    selected_svc: String,
    route_word_ids: Vec<String>,
    route_overlay_ids: Vec<String>,
    svc_test_seq: u64,
    ocr_snapshot: Option<hoverdict_core::platform::ocr::ppocr::OcrStorageStatus>,
    ocr_scan_running: bool,
    ocr_scan_again: bool,
    ocr_jobs: usize,
    ocr_poll_scheduled: bool,
    svc_tests: HashMap<String, ServiceTestState>,
    delete_confirm_gen: u64,
    delete_confirm_sid: String,
    ocr_delete_all_gen: u64,
    history_clear_confirm_gen: u64,
    saved_gen: u64,
    failed_gen: u64,
    vocab: Vec<VocabEntry>,
    vocab_display_limit: usize,
    history: Vec<HistoryEntry>,
    review: ReviewState,
}

pub struct SettingsController {
    inner: Arc<Mutex<SettingsInner>>,
    save_gen: Arc<AtomicU64>,
}

impl SettingsController {
    /// The close/quit continuation runs only for the current, persisted draft.
    pub fn finish_save(&self, win: &SettingsWindow, ctx: &Arc<AppContext>,
                       done: impl FnOnce() + Send + 'static) {
        win.set_footer_status("正在保存，完成后关闭…".into());
        win.set_footer_status_kind(0);
        let gen = self.save_gen.load(Ordering::SeqCst);
        enqueue_save(win.as_weak(), ctx.clone(), self.inner.clone(),
                     self.save_gen.clone(), gen, 0, Some(Box::new(done)));
    }

    pub fn attach(win: &SettingsWindow, ctx: Arc<AppContext>) -> Self {
        let cfg = controller::get_config(&ctx);
        let last_saved_hotkeys = cfg.hotkeys.clone();
        let catalog = controller::get_service_catalog();
        let icons = controller::resolve_service_icons(&ctx);
        let secret_status = controller::get_secret_status();

        let inner = Arc::new(Mutex::new(SettingsInner {
            cfg,
            last_saved_hotkeys,
            catalog,
            icons,
            undecryptable: secret_status.undecryptable_services,
            selected_svc: String::new(),
            route_word_ids: Vec::new(),
            route_overlay_ids: Vec::new(),
            svc_test_seq: 0,
            ocr_snapshot: None,
            ocr_scan_running: false,
            ocr_scan_again: false,
            ocr_jobs: 0,
            ocr_poll_scheduled: false,
            svc_tests: HashMap::new(),
            delete_confirm_gen: 0,
            delete_confirm_sid: String::new(),
            ocr_delete_all_gen: 0,
            history_clear_confirm_gen: 0,
            saved_gen: 0,
            failed_gen: 0,
            vocab: Vec::new(),
            vocab_display_limit: 200,
            history: Vec::new(),
            review: ReviewState::default(),
        }));
        let save_gen = Arc::new(AtomicU64::new(0));
        {
            let weak = win.as_weak();
            let ctx_discard = Arc::clone(&ctx);
            let sg = save_gen.clone();
            let draft = inner.clone();
            win.on_discard_failed_edit(move || {
                let Some(w) = weak.upgrade() else { return };
                if !w.get_can_discard_failed_edit() { return }
                let actual = controller::get_config(&ctx_discard);
                if let Ok(mut g) = draft.lock() {
                    if sg.load(Ordering::SeqCst) != g.failed_gen { return }
                    g.cfg = actual;
                    g.last_saved_hotkeys = g.cfg.hotkeys.clone();
                    g.saved_gen = sg.fetch_add(1, Ordering::SeqCst) + 1;
                }
                w.set_can_discard_failed_edit(false);
                ctx_discard.destroy_window(WindowId::Settings);
            });
        }

        win.set_app_version(controller::get_app_version().into());
        #[cfg(target_os = "macos")]
        {
            use hoverdict_core::platform::{screencast, selection};
            let check_count = std::cell::Cell::new(0u32);
            let refresh = move |w: &SettingsWindow, manual: bool| {
                let label = |ok| if ok { "已允许" } else { "未允许" };
                let ax = selection::ax_granted();
                let cap = screencast::capture_granted();
                let input = if hoverdict_core::platform::hotkeys::using_key_events() {
                    "快捷键正在使用只读事件。"
                } else {
                    "快捷键正在轮询。若有漏按，可允许输入监控并重启。"
                };
                let prefix = if manual {
                    let n = check_count.get().saturating_add(1);
                    check_count.set(n);
                    format!("✓ 已重新检测（第 {n} 次）：")
                } else {
                    String::new()
                };
                w.set_mac_permissions(format!(
                    "{prefix}辅助功能 {}　屏幕录制 {}。{input} 授权后请重新检测，若仍未生效请退出并重新打开。",
                    label(ax), label(cap)
                ).into());
                if manual {
                    w.set_footer_status(format!(
                        "✓ 权限检测完成：辅助功能 {} · 屏幕录制 {}",
                        label(ax), label(cap)
                    ).into());
                }
            };
            refresh(win, false);
            if let Ok(exe) = std::env::current_exe() {
                win.set_mac_location(exe.display().to_string().into());
            }
            let weak = win.as_weak();
            win.on_mac_privacy(move |action| {
                if action == 4 {
                    if let Some(w) = weak.upgrade() {
                        let opening = !w.get_mac_reset_open();
                        if opening {
                            let ax_ok = selection::ax_granted();
                            let cap_ok = screencast::capture_granted();
                            let listen_ok = hoverdict_core::platform::hotkeys::using_key_events();
                            // Pre-check any failed preflight items; if all preflights report true
                            // (common after ad-hoc update), pre-check AX + ScreenCapture so user
                            // can directly reset them without guessing.
                            if ax_ok && cap_ok && listen_ok {
                                w.set_mac_reset_ax(true);
                                w.set_mac_reset_cap(true);
                                w.set_mac_reset_listen(false);
                            } else {
                                w.set_mac_reset_ax(!ax_ok);
                                w.set_mac_reset_cap(!cap_ok);
                                w.set_mac_reset_listen(!listen_ok);
                            }
                        }
                        w.set_mac_reset_open(opening);
                    }
                    return;
                }
                if action == 0 {
                    hoverdict_core::platform::hotkeys::request_listener_refresh();
                }
                let pane = match action {
                    1 => {
                        selection::ensure_ax_trusted();
                        Some("Accessibility")
                    }
                    2 => {
                        screencast::ensure_screen_capture_permission();
                        Some("ScreenCapture")
                    }
                    3 => Some("ListenEvent"),
                    _ => None,
                };
                if let Some(pane) = pane {
                    let url = format!("x-apple.systempreferences:com.apple.preference.security?Privacy_{pane}");
                    hoverdict_core::runtime::spawn(async move {
                        let _ = tokio::task::spawn_blocking(move || {
                            std::process::Command::new("/usr/bin/open").arg(url).status()
                        }).await;
                    });
                }
                if let Some(w) = weak.upgrade() {
                    refresh(&w, action == 0);
                }
            });
            let weak_r = win.as_weak();
            win.on_mac_reset_confirmed(move |reset_ax, reset_cap, reset_listen| {
                let Some(w) = weak_r.upgrade() else { return };
                if w.get_mac_reset_busy() {
                    return;
                }
                if !reset_ax && !reset_cap && !reset_listen {
                    w.set_footer_status("请至少勾选一项要重置的权限".into());
                    w.set_footer_status_kind(2);
                    return;
                }
                w.set_mac_reset_busy(true);
                w.set_footer_status("正在执行 macOS 权限重置…".into());
                w.set_footer_status_kind(0);
                let weak_c = weak_r.clone();
                hoverdict_core::runtime::spawn(async move {
                    let outcomes = tokio::task::spawn_blocking(move || {
                        let res = hoverdict_core::platform::reset_selected_permissions(
                            reset_ax,
                            reset_cap,
                            reset_listen,
                        );
                        // Open the first successfully reset pane so user can re-enable right away
                        if let Some(first_ok) = res.iter().find(|r| r.ok) {
                            let url = format!(
                                "x-apple.systempreferences:com.apple.preference.security?Privacy_{}",
                                first_ok.service
                            );
                            let _ = std::process::Command::new("/usr/bin/open").arg(url).status();
                        }
                        res
                    })
                    .await;
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(w) = weak_c.upgrade() else { return };
                        w.set_mac_reset_busy(false);
                        match outcomes {
                            Ok(list) if !list.is_empty() => {
                                let ok_count = list.iter().filter(|r| r.ok).count();
                                let fail_count = list.len() - ok_count;
                                let summary = list
                                    .iter()
                                    .map(|r| {
                                        if r.ok {
                                            format!("{}：{}", r.label, r.detail)
                                        } else {
                                            format!("{}：失败（{}）", r.label, r.detail)
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join("；");
                                w.set_mac_permissions(format!(
                                    "{summary}。请在系统设置重新勾选后彻底退出并重开应用。"
                                ).into());
                                if fail_count == 0 {
                                    w.set_mac_reset_open(false);
                                    w.set_footer_status(format!("✓ 已重置 {ok_count} 项权限，待重新授权").into());
                                    w.set_footer_status_kind(1);
                                } else {
                                    w.set_footer_status(format!("重置完成：成功 {ok_count} 项，失败 {fail_count} 项").into());
                                    w.set_footer_status_kind(2);
                                }
                            }
                            Ok(_) => {
                                w.set_footer_status("未执行任何重置命令".into());
                                w.set_footer_status_kind(2);
                            }
                            Err(e) => {
                                w.set_footer_status(format!("重置任务异常：{e}").into());
                                w.set_footer_status_kind(2);
                            }
                        }
                    });
                });
            });
        }
        win.set_can_reauth_screencast(controller::can_reauth_screencast());
        win.set_secret_plaintext_warn(secret_status.backend == "plaintext_0600");
        if controller::is_config_write_blocked() {
            win.set_footer_status(
                "未能读取原配置文件，已开启只读保护（暂不写入 config.json，请修复权限后重启）"
                    .into(),
            );
            win.set_footer_status_kind(2);
        }

        if let Some(ver) = controller::take_just_updated(&ctx) {
            win.set_active_tab(6);
            win.set_update_status(format!("✓ 已成功更新至 v{ver}").into());
            win.set_update_status_kind(1);
        }

        sync_all_config_to_ui(win, &inner);
        sync_ocr_storage_ui(win, &inner);

        // Async hydrate log info, vocab, history, running apps
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            hoverdict_core::runtime::spawn(async move {
                let epoch = controller::history_epoch();
                let (log_info, vocab, history) = tokio::join!(
                    controller::get_log_info(),
                    controller::get_vocab(),
                    controller::get_query_history(),
                );
                if let Ok(mut g) = inner_c.lock() {
                    g.vocab = vocab;
                    if epoch == controller::history_epoch() { g.history = history; }
                }
                let inner_ui = Arc::clone(&inner_c);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_log_path(log_info.path.into());
                        w.set_log_size_label(format!("{:.1} KB", log_info.size_bytes as f64 / 1024.0).into());
                        sync_vocab_and_history_ui(&w, &inner_ui);
                        rebuild_review_queue(&w, &inner_ui, false);
                    }
                });
            });
        }

        // Tab switch
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_tab_changed(move |tab| {
                controller::set_hotkey_recording(false);
                if let Some(w) = weak.upgrade() {
                    w.set_recording_hk_idx(-1);
                    if tab == 2 {
                        refresh_running_apps_async(&w, Arc::clone(&inner_c));
                    } else if tab == 3 {
                        w.set_ocr_delete_all_confirm(false);
                        sync_ocr_storage_ui(&w, &inner_c);
                    } else if tab == 5 {
                        w.set_history_clear_confirm(false);
                        refresh_vocab_history_async(&w, Arc::clone(&inner_c));
                    }
                }
            });
        }

        // Tab 0: General
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_general_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                let live_theme = inner_c.lock().ok().and_then(|mut g| {
                    let prev_theme = g.cfg.theme.clone();
                    let prev_font = g.cfg.font_size;
                    g.cfg.theme = match w.get_theme_idx() {
                        1 => "dark".into(),
                        2 => "light".into(),
                        _ => "auto".into(),
                    };
                    g.cfg.font_size = w.get_font_size_val().clamp(12, 20) as u32;
                    g.cfg.auto_start = w.get_auto_start();
                    g.cfg.start_hidden = w.get_start_hidden();
                    g.cfg.mini_auto_hide = w.get_mini_auto_hide();
                    g.cfg.mini_follow_cursor = w.get_mini_follow_cursor();
                    g.cfg.stop_tts_on_hide = w.get_stop_tts_on_hide();
                    g.cfg.tts_mode = match w.get_tts_mode_idx() {
                        1 => "online".into(),
                        2 => "local".into(),
                        3 => "off".into(),
                        _ => "auto".into(),
                    };
                    g.cfg.auto_remove_line_breaks = w.get_auto_remove_line_breaks();
                    g.cfg.auto_split_code_identifier = w.get_auto_split_code_identifier();
                    g.cfg.auto_copy_translation = w.get_auto_copy_translation();
                    g.cfg.hide_failed_services = w.get_hide_failed_services();
                    g.cfg.prioritize_ready_results = w.get_prioritize_ready_results();
                    if g.cfg.theme != prev_theme || g.cfg.font_size != prev_font {
                        Some(hoverdict_core::state::ThemeInfo {
                            dark: hoverdict_core::ui_host::resolve_dark(&g.cfg),
                            font_size: g.cfg.font_size,
                        })
                    } else {
                        None
                    }
                });
                if let Some(theme) = live_theme {
                    let g_theme = w.global::<crate::Theme>();
                    g_theme.set_dark(theme.dark);
                    g_theme.set_font_size(theme.font_size as f32);
                    ctx_c.ui.emit(hoverdict_core::ui_host::UiEvent::ThemeChanged(theme));
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 200);
            });
        }

        // Tab 1: Services
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_service_toggle_enabled(move |sid| {
                let sid_s = sid.to_string();
                let toggled = inner_c
                    .lock()
                    .map(|mut g| {
                        if let Some(svc) = g.cfg.services.get_mut(&sid_s) {
                            svc.enabled = !svc.enabled;
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if toggled {
                    if let Some(w) = weak.upgrade() {
                        sync_services_list_only(&w, &inner_c);
                        sync_hover_service_list(&w, &inner_c);
                    }
                    schedule_save(
                        weak.clone(),
                        Arc::clone(&ctx_c),
                        Arc::clone(&inner_c),
                        Arc::clone(&sg),
                        150,
                    );
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_service_toggle_expand(move |sid| {
                let sid_s = sid.to_string();
                if let Ok(mut g) = inner_c.lock() {
                    if g.selected_svc == sid_s {
                        g.selected_svc.clear();
                    } else {
                        g.selected_svc = sid_s;
                    }
                    g.delete_confirm_gen += 1;
                    g.delete_confirm_sid.clear();
                }
                if let Some(w) = weak.upgrade() {
                    w.set_svc_delete_confirm(false);
                    sync_services_ui(&w, &inner_c);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_service_add_custom(move || {
                let id = format!(
                    "custom_{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..6]
                );
                let scfg = ServiceConfig {
                    enabled: true,
                    auto_translate: true,
                    query_word: true,
                    query_sentence: true,
                    builtin: false,
                    name: "自定义 OpenAI".into(),
                    endpoint: "https://api.openai.com/v1/chat/completions".into(),
                    api_key: String::new(),
                    model: "gpt-4o-mini".into(),
                    icon_url: String::new(),
                    prompt: String::new(),
                };
                if let Ok(mut g) = inner_c.lock() {
                    g.cfg.services.insert(id.clone(), scfg);
                    g.cfg.service_order.push(id.clone());
                    g.selected_svc = id;
                }
                if let Some(w) = weak.upgrade() {
                    sync_services_ui(&w, &inner_c);
                    sync_hover_service_list(&w, &inner_c);
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 100);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_service_detail_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                let mut invalidated_test = false;
                if let Ok(mut g) = inner_c.lock() {
                    let sid = g.selected_svc.clone();
                    if let Some(svc) = g.cfg.services.get_mut(&sid) {
                        let prev_ep = svc.endpoint.clone();
                        let prev_key = svc.api_key.clone();
                        let prev_model = svc.model.clone();
                        let prev_prompt = svc.prompt.clone();
                        if !svc.builtin {
                            svc.name = w.get_sel_svc_name().to_string();
                        }
                        if sid == "bing" || sid == "bing_dict" {
                            svc.endpoint = match w.get_sel_svc_bing_ep_idx() {
                                1 => "cn.bing.com".into(),
                                2 => "www.bing.com".into(),
                                _ => String::new(),
                            };
                        } else if w.get_sel_svc_has_key() {
                            svc.endpoint = w.get_sel_svc_endpoint().to_string();
                            svc.api_key = w.get_sel_svc_api_key().to_string();
                        }
                        if w.get_sel_svc_is_ai() {
                            svc.model = w.get_sel_svc_model().to_string();
                            svc.prompt = w.get_sel_svc_prompt().to_string();
                        }
                        if svc.endpoint != prev_ep
                            || svc.api_key != prev_key
                            || svc.model != prev_model
                            || svc.prompt != prev_prompt
                        {
                            invalidated_test = true;
                        }
                    }
                    if invalidated_test {
                        g.svc_tests.remove(&sid);
                    }
                }
                if invalidated_test {
                    w.set_svc_testing(false);
                    w.set_svc_test_status("".into());
                    w.set_svc_test_kind(0);
                }
                sync_services_list_only(&w, &inner_c);
                sync_hover_service_list(&w, &inner_c);
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 350);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_service_test_clicked(move || {
                let Some(w) = weak.upgrade() else { return };
                let started = inner_c.lock().ok().and_then(|mut g| {
                    let sid = g.selected_svc.clone();
                    if g.svc_tests.get(&sid).map(|t| t.testing).unwrap_or(false) {
                        return None;
                    }
                    let scfg = g.cfg.services.get(&sid)?.clone();
                    g.svc_test_seq = g.svc_test_seq.wrapping_add(1);
                    let req_id = g.svc_test_seq;
                    g.svc_tests.insert(
                        sid.clone(),
                        ServiceTestState {
                            req_id,
                            testing: true,
                            status: "正在测试连接…".into(),
                            kind: 0,
                        },
                    );
                    Some((sid, scfg, req_id))
                });
                let Some((sid, scfg, req_id)) = started else { return };
                w.set_svc_testing(true);
                w.set_svc_test_status("正在测试连接…".into());
                w.set_svc_test_kind(0);
                if !scfg.builtin && scfg.icon_url.is_empty() && !scfg.endpoint.trim().is_empty() {
                    let ctx_ic = Arc::clone(&ctx_c);
                    let inner_ic = Arc::clone(&inner_c);
                    let weak_ic = weak.clone();
                    let sg_ic = Arc::clone(&sg);
                    let sid_ic = sid.clone();
                    let ep_ic = scfg.endpoint.clone();
                    let name_ic = scfg.name.clone();
                    hoverdict_core::runtime::spawn(async move {
                        if let Some(fetched) =
                            controller::fetch_service_icon(&ctx_ic, ep_ic.clone(), name_ic).await
                        {
                            let applied = inner_ic
                                .lock()
                                .map(|mut g| {
                                    let matches_ep = g
                                        .cfg
                                        .services
                                        .get(&sid_ic)
                                        .map(|s| s.endpoint == ep_ic)
                                        .unwrap_or(false);
                                    if !matches_ep {
                                        return false;
                                    }
                                    if let Some(svc) = g.cfg.services.get_mut(&sid_ic) {
                                        svc.icon_url = fetched.stored;
                                    }
                                    g.icons.insert(sid_ic, fetched.display);
                                    true
                                })
                                .unwrap_or(false);
                            if applied {
                                let weak_ui = weak_ic.clone();
                                let inner_ui = Arc::clone(&inner_ic);
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(w) = weak_ui.upgrade() {
                                        sync_services_ui(&w, &inner_ui);
                                    }
                                });
                                schedule_save(weak_ic, ctx_ic, inner_ic, sg_ic, 120);
                            }
                        }
                    });
                }
                let ctx_run = Arc::clone(&ctx_c);
                let inner_run = Arc::clone(&inner_c);
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let res = controller::test_service(&ctx_run, sid.clone(), scfg).await;
                    let (msg, kind) = if let Some(err) = res.error {
                        (format!("✕ 失败：{err}"), 2)
                    } else {
                        let preview = crate::mini::extract_result_text(&res);
                        let short: String = preview.chars().take(48).collect();
                        (format!("✓ {}ms · hello → {short}", res.timing_ms), 1)
                    };
                    let should_update_ui = inner_run
                        .lock()
                        .map(|mut g| {
                            if let Some(st) = g.svc_tests.get_mut(&sid) {
                                if st.req_id != req_id {
                                    return false;
                                }
                                st.testing = false;
                                st.status = msg.clone();
                                st.kind = kind;
                                g.selected_svc == sid
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if should_update_ui {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak_c.upgrade() {
                                w.set_svc_testing(false);
                                w.set_svc_test_status(msg.into());
                                w.set_svc_test_kind(kind);
                            }
                        });
                    }
                });
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_service_fetch_icon_clicked(move || {
                let pair = inner_c.lock().ok().and_then(|mut g| {
                    let sid = g.selected_svc.clone();
                    if g.svc_tests.get(&sid).is_some_and(|st| st.testing) {
                        return None;
                    }
                    let scfg = g.cfg.services.get(&sid)?.clone();
                    g.svc_test_seq = g.svc_test_seq.wrapping_add(1);
                    let req_id = g.svc_test_seq;
                    g.svc_tests.insert(
                        sid.clone(),
                        ServiceTestState {
                            req_id,
                            testing: false,
                            status: "正在获取网站图标…".into(),
                            kind: 0,
                        },
                    );
                    Some((sid, scfg.endpoint, scfg.name, req_id))
                });
                let Some((sid, ep, name, req_id)) = pair else { return };
                if let Some(w) = weak.upgrade() {
                    w.set_svc_test_status("正在获取网站图标…".into());
                    w.set_svc_test_kind(0);
                }
                let ctx_run = Arc::clone(&ctx_c);
                let inner_run = Arc::clone(&inner_c);
                let weak_c = weak.clone();
                let sg_c = Arc::clone(&sg);
                hoverdict_core::runtime::spawn(async move {
                    if let Some(fetched) =
                        controller::fetch_service_icon(&ctx_run, ep.clone(), name).await
                    {
                        let (applied, is_sel) = inner_run
                            .lock()
                            .map(|mut g| {
                                let matches_ep = g
                                    .cfg
                                    .services
                                    .get(&sid)
                                    .map(|s| s.endpoint == ep)
                                    .unwrap_or(false);
                                if !matches_ep {
                                    return (false, false);
                                }
                                if let Some(svc) = g.cfg.services.get_mut(&sid) {
                                    svc.icon_url = fetched.stored;
                                }
                                g.icons.insert(sid.clone(), fetched.display);
                                if let Some(st) = g.svc_tests.get_mut(&sid) {
                                    if st.req_id == req_id {
                                        st.status = "✓ 已获取并缓存图标".into();
                                        st.kind = 1;
                                    }
                                }
                                (true, g.selected_svc == sid)
                            })
                            .unwrap_or((false, false));
                        if applied {
                            let weak_ui = weak_c.clone();
                            let inner_ui = Arc::clone(&inner_run);
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak_ui.upgrade() {
                                    sync_services_ui(&w, &inner_ui);
                                    if is_sel {
                                        w.set_svc_test_status("✓ 已获取并缓存图标".into());
                                        w.set_svc_test_kind(1);
                                    }
                                }
                            });
                            schedule_save(weak_c, ctx_run, inner_run, sg_c, 100);
                        }
                    } else {
                        let is_sel = inner_run
                            .lock()
                            .map(|mut g| {
                                if let Some(st) = g.svc_tests.get_mut(&sid) {
                                    if st.req_id == req_id {
                                        st.status = "未获取到该站点的图标，已保留默认图标".into();
                                        st.kind = 2;
                                        return g.selected_svc == sid;
                                    }
                                }
                                false
                            })
                            .unwrap_or(false);
                        if is_sel {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak_c.upgrade() {
                                    w.set_svc_test_status(
                                        "未获取到该站点的图标，已保留默认图标".into(),
                                    );
                                    w.set_svc_test_kind(2);
                                }
                            });
                        }
                    }
                });
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_service_delete_clicked(move |sid| {
                let Some(w) = weak.upgrade() else { return };
                let sid_s = sid.to_string();
                let need_confirm = inner_c
                    .lock()
                    .map(|mut g| {
                        let (is_builtin, has_key, svc_name) =
                            g.cfg.services.get(&sid_s).map(|svc| {
                                (
                                    svc.builtin,
                                    !svc.api_key.trim().is_empty(),
                                    svc.name.clone(),
                                )
                            })?;
                        if is_builtin {
                            return None;
                        }
                        if has_key && g.delete_confirm_sid != sid_s {
                            g.delete_confirm_sid = sid_s.clone();
                            g.delete_confirm_gen += 1;
                            return Some((true, g.delete_confirm_gen, svc_name));
                        }
                        g.delete_confirm_sid.clear();
                        g.delete_confirm_gen += 1;
                        Some((false, g.delete_confirm_gen, svc_name))
                    })
                    .unwrap_or(None);

                let Some((ask_confirm, gen, svc_name)) = need_confirm else {
                    return;
                };

                if ask_confirm {
                    w.set_svc_delete_confirm(true);
                    let label = if svc_name.is_empty() { sid_s.as_str() } else { svc_name.as_str() };
                    w.set_footer_status(format!("请再次点击删除按钮以确认移除「{label}」").into());
                    w.set_footer_status_kind(2);
                    let inner_t = Arc::clone(&inner_c);
                    let weak_t = weak.clone();
                    hoverdict_core::runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        let same = inner_t
                            .lock()
                            .map(|mut g| {
                                if g.delete_confirm_gen == gen {
                                    g.delete_confirm_sid.clear();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if same {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak_t.upgrade() {
                                    w.set_svc_delete_confirm(false);
                                }
                            });
                        }
                    });
                    return;
                }

                w.set_svc_delete_confirm(false);
                if let Ok(mut g) = inner_c.lock() {
                    if g.cfg.services.get(&sid_s).map(|s| !s.builtin).unwrap_or(false) {
                        g.cfg.services.remove(&sid_s);
                        g.icons.remove(&sid_s);
                        g.svc_tests.remove(&sid_s);
                        g.cfg.service_order.retain(|x| x != &sid_s);
                        if g.cfg.hover_service == sid_s {
                            g.cfg.hover_service = "auto".into();
                        }
                        if g.cfg.routing.word.primary == sid_s {
                            g.cfg.routing.word.primary = "auto".into();
                        }
                        if g.cfg.routing.word.fallback == sid_s {
                            g.cfg.routing.word.fallback = "auto".into();
                        }
                        if g.cfg.routing.overlay.primary == sid_s {
                            g.cfg.routing.overlay.primary = "auto".into();
                        }
                        if g.cfg.routing.overlay.fallback == sid_s {
                            g.cfg.routing.overlay.fallback = "auto".into();
                        }
                        g.cfg.routing.overlay.concurrent_services.retain(|x| x != &sid_s);
                        if g.selected_svc == sid_s {
                            g.selected_svc.clear();
                        }
                    }
                }
                sync_services_ui(&w, &inner_c);
                sync_hover_service_list(&w, &inner_c);
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 100);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_service_clear_key_clicked(move || {
                let Some(w) = weak.upgrade() else { return };
                let cleared = inner_c
                    .lock()
                    .map(|mut g| {
                        let sid = g.selected_svc.clone();
                        if sid.is_empty() {
                            return false;
                        }
                        let st = controller::clear_service_undecryptable(&sid);
                        if let Some(svc) = g.cfg.services.get_mut(&sid) {
                            svc.api_key.clear();
                        }
                        g.undecryptable = st.undecryptable_services;
                        true
                    })
                    .unwrap_or(false);
                if cleared {
                    sync_services_ui(&w, &inner_c);
                    // Save full current UI config immediately so any pending debounced edits are preserved.
                    schedule_save(
                        weak.clone(),
                        Arc::clone(&ctx_c),
                        Arc::clone(&inner_c),
                        Arc::clone(&sg),
                        0,
                    );
                }
            });
        }

        // Tab 2: Capture
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_capture_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                if let Ok(mut g) = inner_c.lock() {
                    let mode = match w.get_selection_mode_idx() {
                        1 => "popup",
                        2 => "hotkey",
                        3 => "none",
                        _ => "both",
                    };
                    g.cfg.selection_trigger_mode = mode.into();
                    g.cfg.enable_mouse_selection_popup = matches!(mode, "both" | "popup");
                    if let Ok(ms) = w.get_pop_auto_hide_str().trim().parse::<u64>() {
                        g.cfg.pop_auto_hide_ms = ms.clamp(500, 15_000);
                    }
                    g.cfg.enable_hover_lookup = w.get_enable_hover_lookup();
                    g.cfg.hover_lookup_modifier = match w.get_hover_modifier_idx() {
                        1 => "alt".into(),
                        2 => "shift".into(),
                        3 => "none".into(),
                        _ => "ctrl".into(),
                    };
                    if let Ok(ms) = w.get_selection_hold().trim().parse::<u64>() {
                        g.cfg.selection_hold_ms = ms.min(500);
                    }
                    if let Ok(ms) = w.get_hover_hold().trim().parse::<u64>() {
                        g.cfg.hover_hold_ms = ms.clamp(260, 3000);
                    }
                    if let Ok(ms) = w.get_hover_delay_str().trim().parse::<u64>() {
                        g.cfg.hover_lookup_delay_ms = ms.clamp(150, 3000);
                    }
                    if let Ok(ms) = w.get_hover_auto_hide_str().trim().parse::<u64>() {
                        g.cfg.hover_auto_hide_ms = ms.clamp(800, 30_000);
                    }
                    g.cfg.hover_auto_speak = w.get_hover_auto_speak();
                    g.cfg.hover_auto_favorite = w.get_hover_auto_favorite();
                    g.cfg.hover_hide_on_move = w.get_hover_hide_on_move();
                    g.cfg.keep_hover_cache = w.get_keep_hover_cache();
                    g.cfg.hover_spell_suggest = w.get_hover_spell_suggest();
                    g.cfg.ocr_overlay_replace = w.get_ocr_overlay_replace();
                    g.cfg.ocr_qr_detect = w.get_ocr_qr_detect();
                    g.cfg.selection_overlay_replace = w.get_selection_overlay_replace();
                    g.cfg.overlay_hide_on_scroll = w.get_overlay_hide_on_scroll();
                }
                sync_hover_service_list(&w, &inner_c);
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 350);
            });
        }
        // Tab 1 (Sub-tab 1): Per-scenario Routing
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_routing_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                if let Ok(mut g) = inner_c.lock() {
                    let pick_primary = |idx: i32, order: &[String]| -> String {
                        if idx <= 0 {
                            "auto".into()
                        } else {
                            order.get((idx - 1) as usize).cloned().unwrap_or_else(|| "auto".into())
                        }
                    };
                    let pick_fallback = |idx: i32, order: &[String]| -> String {
                        match idx {
                            i if i <= 0 => "auto".into(),
                            1 => "none".into(),
                            i => order
                                .get((i - 2) as usize)
                                .cloned()
                                .unwrap_or_else(|| "auto".into()),
                        }
                    };
                    let word_ids = g.route_word_ids.clone();
                    let overlay_ids = g.route_overlay_ids.clone();
                    g.cfg.routing.word.primary = pick_primary(w.get_route_word_primary_idx(), &word_ids);
                    g.cfg.routing.word.fallback = pick_fallback(w.get_route_word_fallback_idx(), &word_ids);
                    g.cfg.hover_service = g.cfg.routing.word.primary.clone();

                    g.cfg.routing.overlay.primary =
                        pick_primary(w.get_route_overlay_primary_idx(), &overlay_ids);
                    g.cfg.routing.overlay.fallback =
                        pick_fallback(w.get_route_overlay_fallback_idx(), &overlay_ids);
                    g.cfg.routing.overlay.concurrent = w.get_route_overlay_concurrent();
                }
                sync_hover_service_list(&w, &inner_c);
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 150);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_route_overlay_toggle_concurrent(move |sid| {
                let Some(w) = weak.upgrade() else { return };
                let sid_s = sid.to_string();
                if let Ok(mut g) = inner_c.lock() {
                    let list = &mut g.cfg.routing.overlay.concurrent_services;
                    if let Some(pos) = list.iter().position(|x| x == &sid_s) {
                        list.remove(pos);
                    } else {
                        list.push(sid_s);
                    }
                }
                sync_hover_service_list(&w, &inner_c);
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 150);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_route_overlay_move_concurrent(move |sid, delta| {
                let Some(w) = weak.upgrade() else { return };
                let sid_s = sid.to_string();
                if let Ok(mut g) = inner_c.lock() {
                    let list = &mut g.cfg.routing.overlay.concurrent_services;
                    if let Some(pos) = list.iter().position(|x| x == &sid_s) {
                        let target = if delta < 0 {
                            pos.saturating_sub(1)
                        } else {
                            (pos + 1).min(list.len().saturating_sub(1))
                        };
                        if target != pos {
                            list.swap(pos, target);
                        }
                    }
                }
                sync_hover_service_list(&w, &inner_c);
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 150);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_route_mini_toggle(move |sid, kind| {
                let Some(w) = weak.upgrade() else { return };
                let sid_s = sid.to_string();
                if let Ok(mut g) = inner_c.lock() {
                    if let Some(svc) = g.cfg.services.get_mut(&sid_s) {
                        match kind {
                            0 => svc.auto_translate = !svc.auto_translate,
                            1 => svc.query_word = !svc.query_word,
                            2 => svc.query_sentence = !svc.query_sentence,
                            _ => {}
                        }
                    }
                }
                sync_hover_service_list(&w, &inner_c);
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 150);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_route_mini_move(move |sid, delta| {
                let Some(w) = weak.upgrade() else { return };
                let sid_s = sid.to_string();
                if let Ok(mut g) = inner_c.lock() {
                    let enabled_ids: Vec<String> = g
                        .cfg
                        .service_order
                        .iter()
                        .filter(|id| g.cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
                        .cloned()
                        .collect();
                    if let Some(epos) = enabled_ids.iter().position(|x| x == &sid_s) {
                        let target_epos = if delta < 0 {
                            epos.saturating_sub(1)
                        } else {
                            (epos + 1).min(enabled_ids.len().saturating_sub(1))
                        };
                        if target_epos != epos {
                            let peer_id = &enabled_ids[target_epos];
                            let p1 = g.cfg.service_order.iter().position(|x| x == &sid_s);
                            let p2 = g.cfg.service_order.iter().position(|x| x == peer_id);
                            if let (Some(i1), Some(i2)) = (p1, p2) {
                                g.cfg.service_order.swap(i1, i2);
                            }
                        }
                    }
                }
                sync_hover_service_list(&w, &inner_c);
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 150);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_route_mini_reorder_live(move |from, to| {
                let moved = inner_c
                    .lock()
                    .map(|mut g| {
                        let enabled_ids: Vec<String> = g
                            .cfg
                            .service_order
                            .iter()
                            .filter(|id| g.cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
                            .cloned()
                            .collect();
                        let (Ok(fi), Ok(ti)) = (usize::try_from(from), usize::try_from(to)) else {
                            return false;
                        };
                        if fi >= enabled_ids.len() || ti >= enabled_ids.len() || fi == ti {
                            return false;
                        }
                        let from_id = &enabled_ids[fi];
                        let to_id = &enabled_ids[ti];
                        let p1 = g.cfg.service_order.iter().position(|x| x == from_id);
                        let p2 = g.cfg.service_order.iter().position(|x| x == to_id);
                        if let (Some(i1), Some(i2)) = (p1, p2) {
                            let item = g.cfg.service_order.remove(i1);
                            g.cfg.service_order.insert(i2, item);
                            return true;
                        }
                        false
                    })
                    .unwrap_or(false);
                if moved {
                    if let Some(w) = weak.upgrade() {
                        sync_hover_service_list(&w, &inner_c);
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_route_mini_reorder_commit(move || {
                if let Some(w) = weak.upgrade() {
                    sync_hover_service_list(&w, &inner_c);
                }
                schedule_save(
                    weak.clone(),
                    Arc::clone(&ctx_c),
                    Arc::clone(&inner_c),
                    Arc::clone(&sg),
                    100,
                );
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_reauth_screencast_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    if w.get_reauth_busy() {
                        return;
                    }
                    w.set_reauth_busy(true);
                    w.set_reauth_status("请在系统弹窗中同时勾选所有显示器并点击共享…".into());
                    w.set_reauth_status_kind(0);
                }
                let ctx_run = Arc::clone(&ctx_c);
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let (msg, kind) = match controller::authorize_screencast(&ctx_run).await {
                        Ok(_) => ("✓ 多屏静默截屏授权成功".to_string(), 1),
                        Err(e) => (format!("✕ {e}"), 2),
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_reauth_busy(false);
                            w.set_reauth_status(msg.into());
                            w.set_reauth_status_kind(kind);
                        }
                    });
                });
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_refresh_running_apps(move || {
                if let Some(w) = weak.upgrade() {
                    w.set_footer_status("正在刷新运行中应用…".into());
                    refresh_running_apps_async(&w, Arc::clone(&inner_c));
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_add_blacklist_app(move |app| {
                let norm = app.trim().to_lowercase();
                if norm.is_empty() {
                    return;
                }
                if let Ok(mut g) = inner_c.lock() {
                    if !g.cfg.app_blacklist.contains(&norm) {
                        g.cfg.app_blacklist.push(norm);
                    }
                }
                if let Some(w) = weak.upgrade() {
                    sync_blacklist_ui(&w, &inner_c);
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 100);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_remove_blacklist_app(move |app| {
                let norm = app.trim().to_lowercase();
                if let Ok(mut g) = inner_c.lock() {
                    g.cfg.app_blacklist.retain(|x| x != &norm);
                }
                if let Some(w) = weak.upgrade() {
                    sync_blacklist_ui(&w, &inner_c);
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 100);
            });
        }

        // Tab 4: Hotkeys
        {
            let weak = win.as_weak();
            let rec_gen = Arc::new(AtomicU64::new(0));
            win.on_hotkey_record_start(move |idx| {
                let g = rec_gen.fetch_add(1, Ordering::SeqCst) + 1;
                controller::set_hotkey_recording(true);
                if let Some(w) = weak.upgrade() {
                    w.set_recording_hk_idx(idx);
                    w.invoke_focus_root();
                }
                let weak_t = weak.clone();
                let rec_gen_c = Arc::clone(&rec_gen);
                hoverdict_core::runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    if rec_gen_c.load(Ordering::SeqCst) == g {
                        controller::set_hotkey_recording(false);
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak_t.upgrade() {
                                if w.get_recording_hk_idx() == idx {
                                    w.set_recording_hk_idx(-1);
                                }
                            }
                        });
                    }
                });
            });
        }
        {
            let weak = win.as_weak();
            win.on_hotkey_record_stop(move || {
                controller::set_hotkey_recording(false);
                if let Some(w) = weak.upgrade() {
                    w.set_recording_hk_idx(-1);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_hotkey_clear(move |idx| {
                let key = hotkey_key_for_idx(idx);
                if let Ok(mut g) = inner_c.lock() {
                    g.cfg.hotkeys.insert(key.into(), String::new());
                }
                if let Some(w) = weak.upgrade() {
                    sync_hotkeys_ui(&w, &inner_c);
                    w.set_footer_status("✓ 已恢复默认快捷键".into());
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 100);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_hotkey_reset_presets(move || {
                if let Ok(mut g) = inner_c.lock() {
                    g.cfg.hotkeys = hoverdict_core::core::config::default_hotkeys();
                }
                if let Some(w) = weak.upgrade() {
                    sync_hotkeys_ui(&w, &inner_c);
                    w.set_footer_status("✓ 已恢复默认快捷键".into());
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 100);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_hotkey_key_captured(move |idx, text, ctrl, alt, shift, meta| {
                // Slint reports Command as control on macOS. Native single modifiers
                // are already physical and do not pass through this callback.
                let (ctrl, meta) = physical_modifiers(ctrl, meta, cfg!(target_os = "macos"));
                let Some(formatted) = format_captured_hotkey(idx, text.as_str(), ctrl, alt, shift, meta) else {
                    return;
                };
                let key = hotkey_key_for_idx(idx);
                if let Ok(mut g) = inner_c.lock() {
                    g.cfg.hotkeys.insert(key.into(), formatted);
                }
                controller::set_hotkey_recording(false);
                if let Some(w) = weak.upgrade() {
                    w.set_recording_hk_idx(-1);
                    sync_hotkeys_ui(&w, &inner_c);
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 100);
            });
        }

        // Tab 7: Mouse Gestures (Experimental)
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_gesture_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                if let Ok(mut g) = inner_c.lock() {
                    g.cfg.mouse_gestures.enabled = w.get_gesture_enabled();
                    g.cfg.mouse_gestures.button = if w.get_gesture_button_idx() == 1 {
                        "middle".into()
                    } else {
                        "right".into()
                    };
                    if let Ok(px) = w.get_gesture_min_dist_str().trim().parse::<u32>() {
                        g.cfg.mouse_gestures.min_distance_px = px.clamp(40, 200);
                    }
                    g.cfg
                        .mouse_gestures
                        .actions
                        .insert("R".into(), idx_to_gesture_action(w.get_gesture_act_r()).into());
                    g.cfg
                        .mouse_gestures
                        .actions
                        .insert("L".into(), idx_to_gesture_action(w.get_gesture_act_l()).into());
                    g.cfg
                        .mouse_gestures
                        .actions
                        .insert("U".into(), idx_to_gesture_action(w.get_gesture_act_u()).into());
                    g.cfg
                        .mouse_gestures
                        .actions
                        .insert("D".into(), idx_to_gesture_action(w.get_gesture_act_d()).into());
                    g.cfg
                        .mouse_gestures
                        .actions
                        .insert("DR".into(), idx_to_gesture_action(w.get_gesture_act_dr()).into());
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 250);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_gesture_reset_defaults(move || {
                if let Ok(mut g) = inner_c.lock() {
                    let was_enabled = g.cfg.mouse_gestures.enabled;
                    g.cfg.mouse_gestures = hoverdict_core::core::config::MouseGestureConfig::default();
                    g.cfg.mouse_gestures.enabled = was_enabled;
                }
                if let Some(w) = weak.upgrade() {
                    sync_gesture_ui(&w, &inner_c);
                    w.set_footer_status("✓ 已恢复默认鼠标手势".into());
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 100);
            });
        }

        // Tab 5: Vocab & History & Flashcards
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_vocab_subtab_changed(move |sub| {
                if let Some(w) = weak.upgrade() {
                    if sub == 1 {
                        let needs_init = inner_c
                            .lock()
                            .map(|g| g.review.total == 0)
                            .unwrap_or(true);
                        if needs_init {
                            rebuild_review_queue(&w, &inner_c, false);
                        } else {
                            sync_review_ui(&w, &inner_c);
                        }
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_vocab_search_changed(move |_| {
                if let Ok(mut g) = inner_c.lock() {
                    g.vocab_display_limit = 200;
                }
                if let Some(w) = weak.upgrade() {
                    sync_vocab_ui(&w, &inner_c);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_vocab_load_more(move || {
                if let Ok(mut g) = inner_c.lock() {
                    g.vocab_display_limit = g.vocab_display_limit.saturating_add(200);
                }
                if let Some(w) = weak.upgrade() {
                    sync_vocab_ui(&w, &inner_c);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_history_search_changed(move |_| {
                if let Some(w) = weak.upgrade() {
                    sync_history_ui(&w, &inner_c);
                }
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_vocab_open_word(move |word| {
                controller::open_window(&ctx_c, WindowId::Mini, Some(word.to_string()));
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_vocab_bump(move |word| {
                let ctx_run = Arc::clone(&ctx_c);
                let inner_r = Arc::clone(&inner_c);
                let weak_c = weak.clone();
                let word_s = word.to_string();
                hoverdict_core::runtime::spawn(async move {
                    let Some((cnt, ts)) =
                        controller::bump_vocab_review(&ctx_run, word_s.clone()).await
                    else {
                        return;
                    };
                    let key = word_s.trim().to_lowercase();
                    let mut touched_review = false;
                    if let Ok(mut g) = inner_r.lock() {
                        if let Some(e) = g.vocab.iter_mut().find(|v| v.word.trim().to_lowercase() == key) {
                            e.review_count = cnt;
                            e.updated_at = ts;
                        }
                        if let Some(e) = g
                            .review
                            .queue
                            .iter_mut()
                            .find(|v| v.word.trim().to_lowercase() == key)
                        {
                            e.review_count = cnt;
                            e.updated_at = ts;
                            touched_review = true;
                        }
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            sync_vocab_ui(&w, &inner_r);
                            if touched_review {
                                sync_review_ui(&w, &inner_r);
                            }
                        }
                    });
                });
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_vocab_delete(move |word| {
                let ctx_run = Arc::clone(&ctx_c);
                let word_s = word.to_string();
                hoverdict_core::runtime::spawn(async move {
                    // `controller::delete_vocab` emits `UiEvent::VocabUpdated` on commit,
                    // which calls `SettingsController::refresh_vocab` once (avoiding double refresh).
                    let _ = controller::delete_vocab(&ctx_run, word_s).await;
                });
            });
        }
        {
            let weak = win.as_weak();
            win.on_vocab_export(move |fmt| {
                let fmt_s = fmt.to_string();
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let data = controller::export_vocab(fmt_s.clone()).await;
                    if data.is_empty() {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak_c.upgrade() {
                                w.set_vocab_status("生词本为空，无可导出内容".into());
                                w.set_vocab_status_kind(0);
                            }
                        });
                        return;
                    }
                    let ext = match fmt_s.as_str() {
                        "anki" => "tsv",
                        "csv" => "csv",
                        _ => "md",
                    };
                    let filename = format!("hoverdict-vocab.{ext}");
                    let saved_path = rfd::AsyncFileDialog::new()
                        .set_file_name(&filename)
                        .save_file()
                        .await;
                    let (msg, kind) = if let Some(handle) = saved_path {
                        match handle.write(data.as_bytes()).await {
                            Ok(()) => (format!("✓ 已保存到 {}", handle.file_name()), 1),
                            Err(e) => (format!("保存文件失败：{e}"), 2),
                        }
                    } else {
                        ("已取消导出".to_string(), 0)
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_vocab_status(msg.into());
                            w.set_vocab_status_kind(kind);
                        }
                    });
                });
            });
        }
        {
            let weak = win.as_weak();
            win.on_vocab_copy_all(move || {
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let data = controller::export_vocab("markdown".into()).await;
                    if data.is_empty() {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak_c.upgrade() {
                                w.set_vocab_status("生词本为空，无可复制内容".into());
                                w.set_vocab_status_kind(0);
                            }
                        });
                        return;
                    }
                    let ok = controller::copy_text_async(data).await;
                    let (msg, kind) = if ok {
                        ("✓ 已复制全部生词（Markdown）到剪贴板".to_string(), 1)
                    } else {
                        ("复制失败：无法写入剪贴板，请重试".to_string(), 2)
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_vocab_status(msg.into());
                            w.set_vocab_status_kind(kind);
                        }
                    });
                });
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_history_clear(move || {
                let Some(w) = weak.upgrade() else { return };
                if !w.get_history_clear_confirm() {
                    w.set_history_clear_confirm(true);
                    let gen = inner_c
                        .lock()
                        .map(|mut g| {
                            g.history_clear_confirm_gen += 1;
                            g.history_clear_confirm_gen
                        })
                        .unwrap_or(0);
                    let inner_t = Arc::clone(&inner_c);
                    let weak_t = weak.clone();
                    hoverdict_core::runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        let same = inner_t
                            .lock()
                            .map(|g| g.history_clear_confirm_gen == gen)
                            .unwrap_or(false);
                        if same {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak_t.upgrade() {
                                    w.set_history_clear_confirm(false);
                                }
                            });
                        }
                    });
                    return;
                }
                w.set_history_clear_confirm(false);
                w.set_history_status("正在清空并保存…".into());
                w.set_history_status_kind(0);
                let ctx_run = Arc::clone(&ctx_c);
                let inner_r = Arc::clone(&inner_c);
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let res = controller::clear_query_history(&ctx_run).await;
                    if res.is_ok() {
                        if let Ok(mut g) = inner_r.lock() {
                            g.history.clear();
                        }
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            sync_vocab_and_history_ui(&w, &inner_r);
                            match res {
                                Ok(()) => {
                                    w.set_history_status("✓ 已清空全部查词历史并写入磁盘".into());
                                    w.set_history_status_kind(1);
                                }
                                Err(e) => {
                                    w.set_history_status(format!("清空失败：{e}").into());
                                    w.set_history_status_kind(2);
                                }
                            }
                        }
                    });
                });
            });
        }

        // Flashcard review callbacks
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_review_option_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                rebuild_review_queue(&w, &inner_c, false);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_review_display_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                let changed = inner_c
                    .lock()
                    .map(|mut g| {
                        let next = w.get_review_auto_speak();
                        let diff = g.cfg.review_auto_speak != next;
                        g.cfg.review_auto_speak = next;
                        diff
                    })
                    .unwrap_or(false);
                sync_review_ui(&w, &inner_c);
                if changed {
                    schedule_save(
                        weak.clone(),
                        Arc::clone(&ctx_c),
                        Arc::clone(&inner_c),
                        Arc::clone(&sg),
                        200,
                    );
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_review_reveal(move || {
                let Some(w) = weak.upgrade() else { return };
                let speak_pair = inner_c.lock().ok().and_then(|mut g| {
                    g.review.revealed = true;
                    if g.cfg.review_auto_speak {
                        let top = g.review.queue.first()?;
                        Some((top.word.clone(), top.lang.clone()))
                    } else {
                        None
                    }
                });
                sync_review_ui(&w, &inner_c);
                if let Some((word, lang)) = speak_pair {
                    controller::speak_text(&ctx_c, word, lang, None);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            win.on_review_speak(move || {
                if let Ok(g) = inner_c.lock() {
                    if let Some(top) = g.review.queue.first() {
                        controller::speak_text(&ctx_c, top.word.clone(), top.lang.clone(), None);
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            win.on_review_open_mini(move || {
                if let Ok(g) = inner_c.lock() {
                    if let Some(top) = g.review.queue.first() {
                        controller::open_window(&ctx_c, WindowId::Mini, Some(top.word.clone()));
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_review_skip(move || {
                if let Ok(mut g) = inner_c.lock() {
                    if g.review.queue.len() > 1 {
                        let first = g.review.queue.remove(0);
                        g.review.queue.push(first);
                        g.review.revealed = false;
                    }
                }
                if let Some(w) = weak.upgrade() {
                    sync_review_ui(&w, &inner_c);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_review_again(move || {
                if let Ok(mut g) = inner_c.lock() {
                    if !g.review.queue.is_empty() {
                        let card = g.review.queue.remove(0);
                        g.review.weak_set.insert(card.word.clone());
                        g.review.again_count += 1;
                        let pos = 3.min(g.review.queue.len());
                        g.review.queue.insert(pos, card);
                        g.review.revealed = false;
                    }
                }
                if let Some(w) = weak.upgrade() {
                    sync_review_ui(&w, &inner_c);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_review_know(move || {
                let popped = inner_c.lock().ok().and_then(|mut g| {
                    if g.review.queue.is_empty() {
                        return None;
                    }
                    let card = g.review.queue.remove(0);
                    g.review.mastered += 1;
                    g.review.revealed = false;
                    if g.review.queue.is_empty() {
                        g.review.done = true;
                    }
                    Some(card)
                });
                if let Some(w) = weak.upgrade() {
                    sync_review_ui(&w, &inner_c);
                }
                if let Some(card) = popped {
                    let ctx_run = Arc::clone(&ctx_c);
                    let inner_r = Arc::clone(&inner_c);
                    let weak_c = weak.clone();
                    hoverdict_core::runtime::spawn(async move {
                        let res = controller::bump_vocab_review(&ctx_run, card.word.clone()).await;
                        match res {
                            Some((cnt, ts)) => {
                                let key = card.word.trim().to_lowercase();
                                if let Ok(mut g) = inner_r.lock() {
                                    if let Some(e) = g
                                        .vocab
                                        .iter_mut()
                                        .find(|v| v.word.trim().to_lowercase() == key)
                                    {
                                        e.review_count = cnt;
                                        e.updated_at = ts;
                                    }
                                }
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(w) = weak_c.upgrade() {
                                        sync_vocab_ui(&w, &inner_r);
                                    }
                                });
                            }
                            None => {
                                // Disk write failed: roll back the optimistic review advance.
                                if let Ok(mut g) = inner_r.lock() {
                                    g.review.queue.insert(0, card);
                                    g.review.mastered = g.review.mastered.saturating_sub(1);
                                    g.review.done = false;
                                }
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(w) = weak_c.upgrade() {
                                        sync_review_ui(&w, &inner_r);
                                    }
                                });
                            }
                        }
                    });
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_review_restart(move |only_weak| {
                if let Some(w) = weak.upgrade() {
                    rebuild_review_queue(&w, &inner_c, only_weak);
                }
            });
        }

        // Tab 3: OCR Settings
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_ocr_config_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                if let Ok(mut g) = inner_c.lock() {
                    g.cfg.ocr.overlay.engine = if w.get_ocr_overlay_engine_idx() == 1 {
                        OCR_ENGINE_PPOCR_V6.into()
                    } else {
                        OCR_ENGINE_SYSTEM.into()
                    };
                    g.cfg.ocr.overlay.det_model = if w.get_ocr_overlay_det_idx() == 1 {
                        PPOCR_DET_SMALL.into()
                    } else {
                        PPOCR_DET_TINY.into()
                    };
                    g.cfg.ocr.overlay.rec_model = if w.get_ocr_overlay_rec_idx() == 0 {
                        PPOCR_REC_TINY.into()
                    } else {
                        PPOCR_REC_SMALL.into()
                    };

                    g.cfg.ocr.snip_text.engine = if w.get_ocr_snip_engine_idx() == 1 {
                        OCR_ENGINE_PPOCR_V6.into()
                    } else {
                        OCR_ENGINE_SYSTEM.into()
                    };
                    g.cfg.ocr.snip_text.det_model = if w.get_ocr_snip_det_idx() == 1 {
                        PPOCR_DET_SMALL.into()
                    } else {
                        PPOCR_DET_TINY.into()
                    };
                    g.cfg.ocr.snip_text.rec_model = if w.get_ocr_snip_rec_idx() == 0 {
                        PPOCR_REC_TINY.into()
                    } else {
                        PPOCR_REC_SMALL.into()
                    };

                    g.cfg.ocr.hover.engine = if w.get_ocr_hover_engine_idx() == 1 {
                        OCR_ENGINE_PPOCR_V6.into()
                    } else {
                        OCR_ENGINE_SYSTEM.into()
                    };
                    g.cfg.ocr.hover.det_model = if w.get_ocr_hover_det_idx() == 1 {
                        PPOCR_DET_SMALL.into()
                    } else {
                        PPOCR_DET_TINY.into()
                    };
                    g.cfg.ocr.hover.rec_model = if w.get_ocr_hover_rec_idx() == 1 {
                        PPOCR_REC_SMALL.into()
                    } else {
                        PPOCR_REC_TINY.into()
                    };

                    let mode = |idx| match idx {
                        1 => "display",
                        2 => "display_inline",
                        _ => "off",
                    };
                    let overlay = mode(w.get_formula_overlay_idx());
                    let snip = mode(w.get_formula_snip_idx());
                    if overlay == "off" && snip == "off"
                        && (g.cfg.ocr.formula_overlay != "off" || g.cfg.ocr.formula_snip != "off")
                    {
                        hoverdict_core::runtime::spawn(async {
                            let _ = tokio::task::spawn_blocking(|| {
                                hoverdict_core::platform::ocr::ppocr::formula::unload(0);
                            }).await;
                        });
                    }
                    g.cfg.ocr.formula_overlay = overlay.into();
                    g.cfg.ocr.formula_snip = snip.into();
                    g.cfg.ocr.cpu_threads = match w.get_ocr_cpu_threads_idx() {
                        1 => 2,
                        2 => 4,
                        3 => 6,
                        4 => 8,
                        _ => 0,
                    };
                    let next_idle_secs = match w.get_ocr_idle_unload_idx() {
                        0 => hoverdict_core::core::config::OCR_IDLE_UNLOAD_IMMEDIATE,
                        1 => 15,
                        2 => 30,
                        3 => 60,
                        4 => 120,
                        6 => 600,
                        7 => 0,
                        _ => 300,
                    };
                    let immediate = next_idle_secs
                        == hoverdict_core::core::config::OCR_IDLE_UNLOAD_IMMEDIATE;
                    hoverdict_core::platform::ocr::ppocr::set_immediate_unload(immediate);
                    if immediate
                        && g.cfg.ocr.idle_unload_secs
                            != hoverdict_core::core::config::OCR_IDLE_UNLOAD_IMMEDIATE
                    {
                        hoverdict_core::runtime::spawn(async {
                            let _ = tokio::task::spawn_blocking(
                                hoverdict_core::platform::ocr::ppocr::unload_all_sessions,
                            )
                            .await;
                        });
                    }
                    g.cfg.ocr.idle_unload_secs = next_idle_secs;
                    g.cfg.ocr.download_mirror = if w.get_ocr_mirror_idx() == 1 {
                        "huggingface".into()
                    } else {
                        "hf_mirror".into()
                    };
                }
                sync_ocr_storage_ui(&w, &inner_c);
                schedule_save(
                    weak.clone(),
                    Arc::clone(&ctx_c),
                    Arc::clone(&inner_c),
                    Arc::clone(&sg),
                    200,
                );
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_ocr_download_clicked(move |comp_id| {
                let cid = comp_id.to_string();
                let mirror = inner_c
                    .lock()
                    .map(|g| g.cfg.ocr.download_mirror.clone())
                    .unwrap_or_else(|_| "hf_mirror".into());
                if let Some(w) = weak.upgrade() {
                    w.set_ocr_delete_all_confirm(false);
                    w.set_ocr_download_busy(true);
                }
                let first = inner_c.lock().is_ok_and(|mut g| {
                    g.ocr_jobs += 1;
                    !std::mem::replace(&mut g.ocr_poll_scheduled, true)
                });
                if first {
                    poll_ocr_progress(weak.clone(), Arc::clone(&inner_c));
                }
                let ctx_run = Arc::clone(&ctx_c);
                let inner_done = Arc::clone(&inner_c);
                let weak_done = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let res = controller::download_ocr_component(&ctx_run, cid, mirror).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_done.upgrade() {
                            if let Ok(mut g) = inner_done.lock() {
                                g.ocr_jobs = g.ocr_jobs.saturating_sub(1);
                            }
                            sync_ocr_storage_ui(&w, &inner_done);
                            match res {
                                Ok(msg) => {
                                    w.set_ocr_download_status(msg.into());
                                    w.set_ocr_download_status_kind(1);
                                }
                                Err(err) => {
                                    w.set_ocr_download_status(err.into());
                                    w.set_ocr_download_status_kind(2);
                                }
                            }
                        }
                    });
                });
            });
        }
        {
            win.on_ocr_download_cancel_clicked(move |comp_id| {
                controller::cancel_ocr_download(comp_id.to_string());
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_ocr_delete_component_clicked(move |comp_id| {
                let cid = comp_id.to_string();
                let inner_done = Arc::clone(&inner_c);
                let weak_done = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    use hoverdict_core::platform::ocr::ppocr::{COMP_MFD, COMP_ORT_RUNTIME};
                    let reset = matches!(cid.as_str(), COMP_MFD | COMP_ORT_RUNTIME);
                    let res = controller::delete_ocr_component(cid).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_done.upgrade() {
                            if reset && res.is_ok() {
                                w.set_formula_overlay_idx(0);
                                w.set_formula_snip_idx(0);
                                w.invoke_ocr_config_changed();
                            } else {
                                sync_ocr_storage_ui(&w, &inner_done);
                            }
                            match res {
                                Ok(msg) => {
                                    w.set_ocr_download_status(msg.into());
                                    w.set_ocr_download_status_kind(1);
                                }
                                Err(err) => {
                                    w.set_ocr_download_status(err.into());
                                    w.set_ocr_download_status_kind(2);
                                }
                            }
                        }
                    });
                });
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_ocr_delete_all_clicked(move || {
                let Some(w) = weak.upgrade() else { return };
                if !w.get_ocr_delete_all_confirm() {
                    w.set_ocr_delete_all_confirm(true);
                    let gen = inner_c
                        .lock()
                        .map(|mut g| {
                            g.ocr_delete_all_gen += 1;
                            g.ocr_delete_all_gen
                        })
                        .unwrap_or(0);
                    let weak_t = weak.clone();
                    let inner_t = Arc::clone(&inner_c);
                    hoverdict_core::runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(4)).await;
                        let _ = slint::invoke_from_event_loop(move || {
                            if inner_t
                                .lock()
                                .map(|g| g.ocr_delete_all_gen == gen)
                                .unwrap_or(false)
                            {
                                if let Some(w) = weak_t.upgrade() {
                                    w.set_ocr_delete_all_confirm(false);
                                }
                            }
                        });
                    });
                    return;
                }
                w.set_ocr_delete_all_confirm(false);
                let ctx_run = Arc::clone(&ctx_c);
                let inner_done = Arc::clone(&inner_c);
                let weak_done = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let res = controller::delete_all_ppocr(&ctx_run).await;
                    let latest_cfg = controller::get_config(&ctx_run);
                    if let Ok(mut g) = inner_done.lock() {
                        g.cfg.ocr = latest_cfg.ocr;
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_done.upgrade() {
                            sync_ocr_config_to_ui(&w, &inner_done);
                            sync_ocr_storage_ui(&w, &inner_done);
                            match res {
                                Ok(msg) => {
                                    w.set_ocr_download_status(msg.into());
                                    w.set_ocr_download_status_kind(1);
                                }
                                Err(err) => {
                                    w.set_ocr_download_status(err.into());
                                    w.set_ocr_download_status_kind(2);
                                }
                            }
                        }
                    });
                });
            });
        }
        {
            let weak = win.as_weak();
            win.on_ocr_unload_memory_clicked(move || {
                let weak = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let result = tokio::task::spawn_blocking(controller::unload_ppocr_sessions).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            if result.is_ok() {
                                w.set_ocr_download_status("✓ 已释放内存中的 ONNX 推理会话".into());
                                w.set_ocr_download_status_kind(1);
                            } else {
                                w.set_ocr_download_status("释放推理会话失败".into());
                                w.set_ocr_download_status_kind(2);
                            }
                        }
                    });
                });
            });
        }

        // Tab 6: Network & About
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let sg = Arc::clone(&save_gen);
            let weak = win.as_weak();
            win.on_network_changed(move || {
                let Some(w) = weak.upgrade() else { return };
                if let Ok(mut g) = inner_c.lock() {
                    g.cfg.proxy_mode = match w.get_proxy_mode_idx() {
                        1 => "custom".into(),
                        2 => "none".into(),
                        _ => "system".into(),
                    };
                    g.cfg.proxy_url = w.get_proxy_url().to_string();
                    g.cfg.auto_update = w.get_auto_update();
                    g.cfg.enable_debug_log = w.get_enable_debug_log();
                }
                schedule_save(weak.clone(), Arc::clone(&ctx_c), Arc::clone(&inner_c), Arc::clone(&sg), 350);
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_check_update_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    if w.get_checking_update() || w.get_applying_update() {
                        return;
                    }
                    w.set_checking_update(true);
                    w.set_update_status("正在检查更新…".into());
                    w.set_update_status_kind(0);
                }
                let ctx_run = Arc::clone(&ctx_c);
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let res = controller::check_update(&ctx_run).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_checking_update(false);
                            match res {
                                Ok(r) => {
                                    w.set_has_update(r.has_update);
                                    w.set_latest_version(r.latest_version.into());
                                    w.set_update_status(r.message.into());
                                    w.set_update_status_kind(if r.has_update { 0 } else { 1 });
                                }
                                Err(e) => {
                                    w.set_update_status(format!("检查更新失败：{e}").into());
                                    w.set_update_status_kind(2);
                                }
                            }
                        }
                    });
                });
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_apply_update_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    if w.get_applying_update() || w.get_checking_update() {
                        return;
                    }
                    w.set_applying_update(true);
                    w.set_update_status("正在下载并校验更新…".into());
                    w.set_update_status_kind(0);
                }
                let ctx_run = Arc::clone(&ctx_c);
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let res = controller::apply_update(&ctx_run).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_applying_update(false);
                            match res {
                                Ok(r) => {
                                    w.set_update_status(r.message.into());
                                    w.set_update_status_kind(1);
                                }
                                Err(e) => {
                                    w.set_update_status(format!("更新失败：{e}").into());
                                    w.set_update_status_kind(2);
                                }
                            }
                        }
                    });
                });
            });
        }
        {
            let weak = win.as_weak();
            win.on_copy_log_path(move || {
                let p = weak
                    .upgrade()
                    .map(|w| w.get_log_path().to_string())
                    .unwrap_or_default();
                if p.is_empty() {
                    return;
                }
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let ok = controller::copy_text_async(p).await;
                    let msg = if ok {
                        "✓ 已复制日志文件路径"
                    } else {
                        "复制失败：无法写入剪贴板"
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_log_status(msg.into());
                            w.set_log_status_kind(if ok { 1 } else { 2 });
                        }
                    });
                });
            });
        }
        {
            let weak = win.as_weak();
            win.on_clear_log_clicked(move || {
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let _ = controller::clear_log().await;
                    let info = controller::get_log_info().await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_log_path(info.path.into());
                            w.set_log_size_label(format!("{:.1} KB", info.size_bytes as f64 / 1024.0).into());
                            w.set_log_status("✓ 已清空诊断日志".into());
                            w.set_log_status_kind(1);
                        }
                    });
                });
            });
        }

        Self { inner, save_gen }
    }

    pub fn on_single_modifier_captured(
        &self,
        win: &SettingsWindow,
        ctx: &Arc<AppContext>,
        mod_name: &str,
    ) {
        if win.get_recording_hk_idx() != 1 {
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            g.cfg
                .hotkeys
                .insert("translate_selection".into(), mod_name.to_string());
        }
        controller::set_hotkey_recording(false);
        win.set_recording_hk_idx(-1);
        sync_hotkeys_ui(win, &self.inner);
        schedule_save(
            win.as_weak(),
            Arc::clone(ctx),
            Arc::clone(&self.inner),
            Arc::clone(&self.save_gen),
            100,
        );
    }

    pub fn refresh_vocab(&self, win: &SettingsWindow) {
        refresh_vocab_async(win, Arc::clone(&self.inner));
    }

    pub fn refresh_history(&self, win: &SettingsWindow) {
        refresh_history_async(win, Arc::clone(&self.inner));
    }

    pub fn sync_external_hover_config(&self, win: &SettingsWindow, ctx: &Arc<AppContext>) {
        let snap = ctx.state.config_snapshot();
        if let Ok(mut g) = self.inner.lock() {
            g.cfg.enable_hover_lookup = snap.enable_hover_lookup;
            g.cfg.hover_lookup_modifier = snap.hover_lookup_modifier.clone();
        }
        win.set_enable_hover_lookup(snap.enable_hover_lookup);
        win.set_hover_modifier_idx(match snap.hover_lookup_modifier.as_str() {
            "alt" => 1,
            "shift" => 2,
            "none" => 3,
            _ => 0,
        });
    }
}

fn hotkey_key_for_idx(idx: i32) -> &'static str {
    match idx {
        0 => "toggle_mini",
        1 => "translate_selection",
        2 => "lookup_selection",
        3 => "ocr_translate",
        4 => "ocr_silent",
        5 => "toggle_hover_free",
        _ => "screenshot_copy",
    }
}

fn physical_modifiers(ctrl: bool, meta: bool, mac: bool) -> (bool, bool) {
    if mac { (meta, ctrl) } else { (ctrl, meta) }
}

fn hotkey_label(spec: &str, mac: bool) -> String {
    if !mac {
        return spec.to_owned();
    }
    spec.split('+').map(|part| match part.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => "⌃",
        "alt" | "option" | "opt" => "⌥",
        "shift" => "⇧",
        "super" | "meta" | "win" | "cmd" | "command" => "⌘",
        _ => part.trim(),
    }).collect::<Vec<_>>().join(" ")
}

fn format_captured_hotkey(
    idx: i32,
    text: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
) -> Option<String> {
    let (key_name, is_fn_key) = match text {
        " " => ("Space".to_string(), false),
        "\t" => ("Tab".to_string(), false),
        "\n" | "\r" => ("Enter".to_string(), false),
        "\u{f704}" => ("F1".to_string(), true),
        "\u{f705}" => ("F2".to_string(), true),
        "\u{f706}" => ("F3".to_string(), true),
        "\u{f707}" => ("F4".to_string(), true),
        "\u{f708}" => ("F5".to_string(), true),
        "\u{f709}" => ("F6".to_string(), true),
        "\u{f70a}" => ("F7".to_string(), true),
        "\u{f70b}" => ("F8".to_string(), true),
        "\u{f70c}" => ("F9".to_string(), true),
        "\u{f70d}" => ("F10".to_string(), true),
        "\u{f70e}" => ("F11".to_string(), true),
        "\u{f70f}" => ("F12".to_string(), true),
        s if s.len() == 1 => {
            let ch = s.chars().next()?;
            if ch.is_ascii_alphanumeric() {
                (ch.to_ascii_uppercase().to_string(), false)
            } else {
                // Note: Slint encodes modifier keys themselves as control chars 0x10..=0x19
                // (e.g. Key.Control == "\u{0011}"); never map control chars to letters!
                return None;
            }
        }
        _ => return None,
    };
    let mut parts = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if meta {
        parts.push("Super");
    }
    if parts.is_empty() && !is_fn_key && idx != 1 {
        return None;
    }
    parts.push(&key_name);
    Some(parts.join("+"))
}

fn schedule_save(
    weak: slint::Weak<SettingsWindow>,
    ctx: Arc<AppContext>,
    inner: Arc<Mutex<SettingsInner>>,
    save_gen: Arc<AtomicU64>,
    delay_ms: u64,
) {
    let gen = save_gen.fetch_add(1, Ordering::SeqCst) + 1;
    enqueue_save(weak, ctx, inner, save_gen, gen, delay_ms, None);
}

fn enqueue_save(
    weak: slint::Weak<SettingsWindow>,
    ctx: Arc<AppContext>,
    inner: Arc<Mutex<SettingsInner>>,
    save_gen: Arc<AtomicU64>,
    gen: u64,
    delay_ms: u64,
    close: Option<Box<dyn FnOnce() + Send>>,
) {
    hoverdict_core::runtime::spawn(async move {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        if save_gen.load(Ordering::SeqCst) != gen { return }
        // Do not cancel save_config on timeout: it may already be writing on
        // the blocking pool. Keep the draft and its actual result together.
        let result = save_draft(&ctx, &inner, &save_gen, gen).await;
        let _ = slint::invoke_from_event_loop(move || {
            if save_gen.load(Ordering::SeqCst) != gen { return }
            let Some(w) = weak.upgrade() else { return };
            w.set_can_discard_failed_edit(false);
            match result {
                Ok(None) => {
                    let status = controller::get_secret_status();
                    w.set_secret_plaintext_warn(status.backend == "plaintext_0600");
                    w.set_footer_status("✓ 已自动保存并生效".into());
                    w.set_footer_status_kind(1);
                    if let Some(done) = close { done(); }
                }
                Ok(Some(conflicts)) => {
                    sync_hotkeys_ui(&w, &inner);
                    w.set_footer_status(format!("快捷键冲突，已恢复原快捷键并保存其余设置：{conflicts}").into());
                    w.set_footer_status_kind(2);
                    // Keep this warning visible until the next close.
                }
                Err(e) => {
                    if let Ok(mut g) = inner.lock() { g.failed_gen = gen; }
                    w.set_can_discard_failed_edit(true);
                    w.set_footer_status(format!("保存失败，已保留草稿，请修正或再次关闭以重试：{e}").into());
                    w.set_footer_status_kind(2);
                }
            }
        });
    });
}

async fn save_draft(ctx: &Arc<AppContext>, inner: &Arc<Mutex<SettingsInner>>,
                    generation: &AtomicU64, gen: u64) -> Result<Option<String>, String> {
    static QUEUE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _slot = QUEUE.lock().await;
    let (mut draft, old_keys) = {
        let g = inner.lock().map_err(|_| "设置状态不可用")?;
        if gen <= g.saved_gen || generation.load(Ordering::SeqCst) != gen {
            return Ok(None);
        }
        (g.cfg.clone(), g.last_saved_hotkeys.clone())
    };
    let submitted = draft.hotkeys.clone();
    let first = controller::save_config(ctx, draft.clone()).await?;
    let mut warning = None;
    if !first.ok {
        if generation.load(Ordering::SeqCst) != gen { return Ok(None) }
        draft.hotkeys = old_keys;
        let fallback = controller::save_config(ctx, draft.clone()).await?;
        if !fallback.ok { return Err(fallback.conflicts.join("、")) }
        warning = Some(first.conflicts.join("、"));
    }
    let mut g = inner.lock().map_err(|_| "设置状态不可用")?;
    if warning.is_some() && g.cfg.hotkeys == submitted {
        g.cfg.hotkeys = draft.hotkeys.clone();
    }
    g.last_saved_hotkeys = draft.hotkeys;
    g.undecryptable = controller::get_secret_status().undecryptable_services;
    g.saved_gen = gen;
    Ok(warning)
}

fn sync_all_config_to_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    {
        let Ok(g) = inner.lock() else { return };
        let c = &g.cfg;
        win.set_theme_idx(match c.theme.as_str() {
            "dark" => 1,
            "light" => 2,
            _ => 0,
        });
        win.set_font_size_val(c.font_size as i32);
        win.set_auto_start(c.auto_start);
        win.set_start_hidden(c.start_hidden);
        win.set_mini_auto_hide(c.mini_auto_hide);
        win.set_mini_follow_cursor(c.mini_follow_cursor);
        win.set_stop_tts_on_hide(c.stop_tts_on_hide);
        win.set_tts_mode_idx(match c.tts_mode.as_str() {
            "online" => 1,
            "local" => 2,
            "off" => 3,
            _ => 0,
        });
        win.set_auto_remove_line_breaks(c.auto_remove_line_breaks);
        win.set_auto_split_code_identifier(c.auto_split_code_identifier);
        win.set_auto_copy_translation(c.auto_copy_translation);
        win.set_hide_failed_services(c.hide_failed_services);
        win.set_prioritize_ready_results(c.prioritize_ready_results);

        win.set_selection_mode_idx(match c.selection_trigger_mode.as_str() {
            "popup" => 1,
            "hotkey" => 2,
            "none" => 3,
            _ => 0,
        });
        win.set_pop_auto_hide_str(c.pop_auto_hide_ms.to_string().into());
        win.set_enable_hover_lookup(c.enable_hover_lookup);
        win.set_hover_modifier_idx(match c.hover_lookup_modifier.as_str() {
            "alt" => 1,
            "shift" => 2,
            "none" => 3,
            _ => 0,
        });
        win.set_selection_hold(c.selection_hold_ms.to_string().into());
        win.set_hover_hold(c.hover_hold_ms.max(260).to_string().into());
        win.set_hover_delay_str(c.hover_lookup_delay_ms.to_string().into());
        win.set_hover_auto_hide_str(c.hover_auto_hide_ms.to_string().into());
        win.set_hover_auto_speak(c.hover_auto_speak);
        win.set_hover_auto_favorite(c.hover_auto_favorite);
        win.set_hover_hide_on_move(c.hover_hide_on_move);
        win.set_keep_hover_cache(c.keep_hover_cache);
        win.set_hover_spell_suggest(c.hover_spell_suggest);
        win.set_ocr_overlay_replace(c.ocr_overlay_replace);
        win.set_ocr_qr_detect(c.ocr_qr_detect);
        win.set_selection_overlay_replace(c.selection_overlay_replace);
        win.set_overlay_hide_on_scroll(c.overlay_hide_on_scroll);

        win.set_review_auto_speak(c.review_auto_speak);
        win.set_proxy_mode_idx(match c.proxy_mode.as_str() {
            "custom" => 1,
            "none" => 2,
            _ => 0,
        });
        win.set_proxy_url(c.proxy_url.clone().into());
        win.set_auto_update(c.auto_update);
        win.set_enable_debug_log(c.enable_debug_log);
    }
    sync_ocr_config_to_ui(win, inner);
    sync_services_ui(win, inner);
    sync_hover_service_list(win, inner);
    sync_blacklist_ui(win, inner);
    sync_hotkeys_ui(win, inner);
    sync_gesture_ui(win, inner);
}

fn sync_services_list_only(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let build_item = |sid: &str, svc: &ServiceConfig| -> SettingsServiceItem {
        let icon_ref = g.icons.get(sid).map(String::as_str).unwrap_or("");
        let (tag, tag_ok) = match sid {
            "bing_dict" | "freedict" => ("仅词典".to_string(), svc.enabled),
            "youdao" => ("词典 · 翻译".to_string(), svc.enabled),
            "google" | "bing" | "mymemory" => ("免配置".to_string(), svc.enabled),
            "deepl" | "baidu" | "tencent" | "caiyun" | "claude" => {
                if !svc.api_key.trim().is_empty() {
                    ("已填密钥".to_string(), true)
                } else {
                    ("需填密钥".to_string(), false)
                }
            }
            _ => {
                if svc.endpoint.trim().is_empty() {
                    ("未填地址".to_string(), false)
                } else if hoverdict_core::core::config::is_local_endpoint(&svc.endpoint) {
                    ("本地模型".to_string(), true)
                } else if !svc.api_key.trim().is_empty() {
                    ("已配置".to_string(), true)
                } else {
                    ("需填密钥".to_string(), false)
                }
            }
        };
        SettingsServiceItem {
            id: sid.into(),
            name: if svc.name.is_empty() {
                sid.into()
            } else {
                svc.name.clone().into()
            },
            icon: load_service_icon(icon_ref),
            enabled: svc.enabled,
            builtin: svc.builtin,
            tag: tag.into(),
            tag_ok,
        }
    };

    const FREE_IDS: &[&str] = &["bing_dict", "youdao", "google", "bing", "freedict", "mymemory"];
    const API_IDS: &[&str] = &["deepl", "baidu", "tencent", "caiyun", "claude"];

    let mut free_items = Vec::new();
    let mut free_enabled = 0usize;
    for &sid in FREE_IDS {
        if let Some(svc) = g.cfg.services.get(sid) {
            if svc.enabled {
                free_enabled += 1;
            }
            free_items.push(build_item(sid, svc));
        }
    }

    let mut api_items = Vec::new();
    let mut api_enabled = 0usize;
    for &sid in API_IDS {
        if let Some(svc) = g.cfg.services.get(sid) {
            if svc.enabled {
                api_enabled += 1;
            }
            api_items.push(build_item(sid, svc));
        }
    }

    let mut custom_items = Vec::new();
    let mut custom_enabled = 0usize;
    for sid in &g.cfg.service_order {
        if let Some(svc) = g.cfg.services.get(sid) {
            if !svc.builtin {
                if svc.enabled {
                    custom_enabled += 1;
                }
                custom_items.push(build_item(sid, svc));
            }
        }
    }

    win.set_free_enabled_badge(format!("已启用 {free_enabled} / {}", free_items.len()).into());
    win.set_api_enabled_badge(format!("已启用 {api_enabled} / {}", api_items.len()).into());
    win.set_api_enabled_count(api_enabled as i32);
    win.set_custom_enabled_badge(
        if custom_items.is_empty() {
            "0 个".into()
        } else {
            format!("已启用 {custom_enabled} / {}", custom_items.len()).into()
        },
    );
    win.set_custom_enabled_count(custom_enabled as i32);
    win.set_free_services_list(ModelRc::from(Rc::new(VecModel::from(free_items))));
    win.set_api_services_list(ModelRc::from(Rc::new(VecModel::from(api_items))));
    win.set_custom_services_list(ModelRc::from(Rc::new(VecModel::from(custom_items))));
}

fn sync_services_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    sync_services_list_only(win, inner);
    let Ok(g) = inner.lock() else { return };
    let sid = g.selected_svc.clone();
    if sid.is_empty() {
        win.set_sel_svc_id("".into());
        return;
    }
    let Some(svc) = g.cfg.services.get(&sid) else {
        win.set_sel_svc_id("".into());
        return;
    };
    let meta = g.catalog.iter().find(|m| m.id == sid);
    let is_ai = !svc.builtin || meta.map(|m| m.is_ai).unwrap_or(false);
    let has_key = is_ai || matches!(sid.as_str(), "deepl" | "baidu" | "tencent" | "caiyun");
    let (key_label, key_placeholder) = match sid.as_str() {
        "deepl" => ("Auth Key", "请输入 DeepL Auth Key（:fx 自动走免费接口）"),
        "baidu" => ("AppID:密钥", "请按 AppID:密钥 格式填写（英文冒号分隔）"),
        "tencent" => ("SecretId:Key", "请按 SecretId:SecretKey 格式填写"),
        "caiyun" => ("API Token", "请输入彩云小译 API Token"),
        "claude" => ("API Key", "请输入 Anthropic x-api-key"),
        _ => ("API Key", "请输入 API Key（本地 Ollama 等可留空）"),
    };
    let is_bing = sid == "bing" || sid == "bing_dict";

    win.set_sel_svc_name(svc.name.clone().into());
    win.set_sel_svc_desc(meta.map(|m| m.description).unwrap_or_default().into());
    win.set_sel_svc_builtin(svc.builtin);
    win.set_sel_svc_is_ai(is_ai);
    win.set_sel_svc_has_key(has_key);
    win.set_sel_svc_key_label(key_label.into());
    win.set_sel_svc_key_placeholder(key_placeholder.into());
    win.set_sel_svc_is_bing(is_bing);
    win.set_sel_svc_endpoint(svc.endpoint.clone().into());
    win.set_sel_svc_bing_ep_idx(match svc.endpoint.as_str() {
        "cn.bing.com" => 1,
        "www.bing.com" => 2,
        _ => 0,
    });
    win.set_sel_svc_api_key(svc.api_key.clone().into());
    win.set_sel_svc_model(svc.model.clone().into());
    win.set_sel_svc_prompt(svc.prompt.clone().into());
    win.set_sel_svc_undecryptable(g.undecryptable.contains(&sid));
    win.set_sel_svc_id(sid.clone().into());
    if let Some(tst) = g.svc_tests.get(&sid) {
        win.set_svc_testing(tst.testing);
        win.set_svc_test_status(tst.status.clone().into());
        win.set_svc_test_kind(tst.kind);
    } else {
        win.set_svc_testing(false);
        win.set_svc_test_status("".into());
        win.set_svc_test_kind(0);
    }
}

fn sync_hover_service_list(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(mut g) = inner.lock() else { return };

    // Resolve what "auto" actually picks right now so dropdowns show concrete service names
    let disp_name = |cfg: &AppConfig, sid: &str| -> String {
        cfg.services
            .get(sid)
            .map(|s| s.name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(sid)
            .to_string()
    };
    let word_auto_primary = {
        let mut tmp = g.cfg.clone();
        tmp.hover_service = "auto".into();
        tmp.routing.word.primary = "auto".into();
        hoverdict_core::services::select_hover_services(&tmp, true)
            .ok()
            .and_then(|v| v.first().cloned())
            .map(|id| format!("自动（当前：{}）", disp_name(&g.cfg, &id)))
            .unwrap_or_else(|| "自动（当前：无可用服务）".into())
    };
    let word_auto_fallback = {
        let mut tmp = g.cfg.clone();
        tmp.routing.word.fallback = "auto".into();
        hoverdict_core::services::select_hover_services(&tmp, true)
            .ok()
            .and_then(|v| v.get(1).cloned())
            .map(|id| format!("自动（当前：{}）", disp_name(&g.cfg, &id)))
            .unwrap_or_else(|| "自动（当前：无备选）".into())
    };
    let overlay_auto_primary = {
        let mut tmp = g.cfg.clone();
        tmp.routing.overlay.primary = "auto".into();
        hoverdict_core::services::select_overlay_services(&tmp, false)
            .first()
            .cloned()
            .map(|id| format!("自动（当前：{}）", disp_name(&g.cfg, &id)))
            .unwrap_or_else(|| "自动（当前：无可用服务）".into())
    };
    let overlay_auto_fallback = {
        let mut tmp = g.cfg.clone();
        tmp.routing.overlay.fallback = "auto".into();
        tmp.routing.overlay.concurrent = false;
        hoverdict_core::services::select_overlay_services(&tmp, false)
            .get(1)
            .cloned()
            .map(|id| format!("自动（当前：{}）", disp_name(&g.cfg, &id)))
            .unwrap_or_else(|| "自动（当前：无备选）".into())
    };

    // Build enabled-only service ID lists for Word and Overlay dropdowns
    let mut word_ids: Vec<String> = Vec::new();
    let mut word_primary_labels = vec![SharedString::from(word_auto_primary)];
    let mut word_fallback_labels = vec![
        SharedString::from(word_auto_fallback),
        SharedString::from("不回退"),
    ];

    let mut overlay_ids: Vec<String> = Vec::new();
    let mut overlay_primary_labels = vec![SharedString::from(overlay_auto_primary)];
    let mut overlay_fallback_labels = vec![
        SharedString::from(overlay_auto_fallback),
        SharedString::from("不回退"),
    ];

    for sid in &g.cfg.service_order {
        let Some(scfg) = g.cfg.services.get(sid) else {
            continue;
        };
        if !scfg.enabled {
            continue;
        }
        let name = if scfg.name.is_empty() {
            sid.as_str()
        } else {
            scfg.name.as_str()
        };
        let is_dict_only = matches!(sid.as_str(), "bing_dict" | "freedict");
        let word_lbl = if is_dict_only {
            SharedString::from(format!("{name}（词典）"))
        } else {
            SharedString::from(name)
        };
        word_ids.push(sid.clone());
        word_primary_labels.push(word_lbl.clone());
        word_fallback_labels.push(word_lbl);

        if !is_dict_only {
            let ov_lbl = SharedString::from(name);
            overlay_ids.push(sid.clone());
            overlay_primary_labels.push(ov_lbl.clone());
            overlay_fallback_labels.push(ov_lbl);
        }
    }

    let idx_primary = |val: &str, ids: &[String]| -> i32 {
        if val == "auto" {
            0
        } else {
            ids.iter()
                .position(|id| id == val)
                .map(|p| (p + 1) as i32)
                .unwrap_or(0)
        }
    };
    let idx_fallback = |val: &str, ids: &[String]| -> i32 {
        match val {
            "auto" => 0,
            "none" => 1,
            other => ids
                .iter()
                .position(|id| id == other)
                .map(|p| (p + 2) as i32)
                .unwrap_or(0),
        }
    };
    fn norm_overlay_val(v: &str) -> &str {
        if v == "bing_dict" {
            "bing"
        } else if v == "freedict" {
            "auto"
        } else {
            v
        }
    }

    let wp_idx = idx_primary(&g.cfg.routing.word.primary, &word_ids);
    let wf_idx = idx_fallback(&g.cfg.routing.word.fallback, &word_ids);
    let op_idx = idx_primary(norm_overlay_val(&g.cfg.routing.overlay.primary), &overlay_ids);
    let of_idx = idx_fallback(norm_overlay_val(&g.cfg.routing.overlay.fallback), &overlay_ids);

    g.route_word_ids = word_ids;
    g.route_overlay_ids = overlay_ids;

    win.set_route_word_primary_labels(ModelRc::from(Rc::new(VecModel::from(word_primary_labels))));
    win.set_route_word_fallback_labels(ModelRc::from(Rc::new(VecModel::from(word_fallback_labels))));
    win.set_route_overlay_primary_labels(ModelRc::from(Rc::new(VecModel::from(
        overlay_primary_labels,
    ))));
    win.set_route_overlay_fallback_labels(ModelRc::from(Rc::new(VecModel::from(
        overlay_fallback_labels,
    ))));
    win.set_route_word_primary_idx(wp_idx);
    win.set_route_word_fallback_idx(wf_idx);
    win.set_route_overlay_primary_idx(op_idx);
    win.set_route_overlay_fallback_idx(of_idx);
    win.set_route_overlay_concurrent(g.cfg.routing.overlay.concurrent);

    // Order concurrent checklist: selected services first in their exact priority order,
    // followed by remaining enabled services in `service_order`.
    let mut conc_items: Vec<RouteConcurrentItem> = Vec::new();
    let mut rank = 0i32;
    for sid in &g.cfg.routing.overlay.concurrent_services {
        if let Some(scfg) = g.cfg.services.get(sid) {
            if scfg.enabled {
                rank += 1;
                let name = if scfg.name.is_empty() {
                    sid.as_str()
                } else {
                    scfg.name.as_str()
                };
                conc_items.push(RouteConcurrentItem {
                    id: sid.clone().into(),
                    name: name.into(),
                    checked: true,
                    priority: rank,
                });
            }
        }
    }
    for sid in &g.cfg.service_order {
        if matches!(sid.as_str(), "bing_dict" | "freedict") {
            continue;
        }
        if g.cfg
            .routing
            .overlay
            .concurrent_services
            .iter()
            .any(|x| x == sid)
        {
            continue;
        }
        if let Some(scfg) = g.cfg.services.get(sid) {
            if scfg.enabled {
                let name = if scfg.name.is_empty() {
                    sid.as_str()
                } else {
                    scfg.name.as_str()
                };
                conc_items.push(RouteConcurrentItem {
                    id: sid.clone().into(),
                    name: name.into(),
                    checked: false,
                    priority: 0,
                });
            }
        }
    }
    win.set_route_overlay_concurrent_list(ModelRc::from(Rc::new(VecModel::from(conc_items))));
    let mini_items: Vec<MiniRouteItem> = g
        .cfg
        .service_order
        .iter()
        .filter_map(|sid| {
            let scfg = g.cfg.services.get(sid)?;
            if !scfg.enabled {
                return None;
            }
            let name = if scfg.name.is_empty() {
                sid.as_str()
            } else {
                scfg.name.as_str()
            };
            Some(MiniRouteItem {
                id: sid.clone().into(),
                name: name.into(),
                auto_translate: scfg.auto_translate,
                query_word: scfg.query_word,
                query_sentence: scfg.query_sentence,
            })
        })
        .collect();
    win.set_route_mini_list(ModelRc::from(Rc::new(VecModel::from(mini_items))));
    win.set_route_word_summary(hoverdict_core::services::describe_word_route(&g.cfg).into());
    win.set_route_overlay_summary(hoverdict_core::services::describe_overlay_route(&g.cfg).into());
    win.set_route_mini_summary(hoverdict_core::services::describe_mini_route(&g.cfg).into());
}

fn refresh_running_apps_async(win: &SettingsWindow, inner: Arc<Mutex<SettingsInner>>) {
    let weak_c = win.as_weak();
    hoverdict_core::runtime::spawn(async move {
        let apps = controller::list_running_apps().await;
        let bl: HashSet<String> = inner
            .lock()
            .map(|g| g.cfg.app_blacklist.iter().cloned().collect())
            .unwrap_or_default();
        let mut list = vec![SharedString::from("选择运行中的应用…")];
        for a in apps {
            if !bl.contains(&a.to_lowercase()) {
                list.push(SharedString::from(a));
            }
        }
        let count = list.len().saturating_sub(1);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak_c.upgrade() {
                w.set_running_apps(ModelRc::from(Rc::new(VecModel::from(list))));
                w.set_running_app_idx(0);
                if w.get_footer_status().as_str() == "正在刷新运行中应用…" {
                    w.set_footer_status(format!("✓ 已刷新运行中应用（{count} 个）").into());
                }
            }
        });
    });
}

fn sync_blacklist_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let mut rows: Vec<BlacklistRow> = Vec::new();
    let mut cur: Vec<SharedString> = Vec::new();
    let mut cur_units = 0usize;
    let max_units = 34usize;
    for app in &g.cfg.app_blacklist {
        let u = app.chars().count() + 4;
        if !cur.is_empty() && cur_units + u > max_units {
            rows.push(BlacklistRow {
                items: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
            });
            cur_units = 0;
        }
        cur.push(SharedString::from(app.as_str()));
        cur_units += u;
    }
    if !cur.is_empty() {
        rows.push(BlacklistRow {
            items: ModelRc::from(Rc::new(VecModel::from(cur))),
        });
    }
    win.set_app_blacklist_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
}

fn sync_hotkeys_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let get = |k: &str| g.cfg.hotkeys.get(k).cloned().unwrap_or_default();
    let mac = cfg!(target_os = "macos");
    win.set_mac_keys(mac);
    let label = |k: &str| SharedString::from(hotkey_label(&get(k), mac));
    win.set_hk_toggle_mini(label("toggle_mini"));
    win.set_single_selection_key(
        hoverdict_core::platform::hotkeys::pure_modifier_hotkey(&get("translate_selection")).is_some(),
    );
    win.set_hk_translate_selection(label("translate_selection"));
    win.set_hk_lookup_selection(label("lookup_selection"));
    win.set_hk_ocr_translate(label("ocr_translate"));
    win.set_hk_ocr_silent(label("ocr_silent"));
    win.set_hk_toggle_hover_free(label("toggle_hover_free"));
    win.set_hk_screenshot_copy(label("screenshot_copy"));
}

fn gesture_action_to_idx(act: &str) -> i32 {
    match act {
        "translate_selection" => 1,
        "toggle_hover_free" => 2,
        "toggle_mini" => 3,
        "ocr_translate" => 4,
        "ocr_silent" => 5,
        "lookup_selection" => 6,
        "screenshot_copy" => 7,
        _ => 0,
    }
}

fn idx_to_gesture_action(idx: i32) -> &'static str {
    match idx {
        1 => "translate_selection",
        2 => "toggle_hover_free",
        3 => "toggle_mini",
        4 => "ocr_translate",
        5 => "ocr_silent",
        6 => "lookup_selection",
        7 => "screenshot_copy",
        _ => "",
    }
}

fn sync_gesture_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let mg = &g.cfg.mouse_gestures;
    let get = |pat: &str| mg.actions.get(pat).map(String::as_str).unwrap_or("");
    win.set_gesture_enabled(mg.enabled);
    win.set_gesture_button_idx(if mg.button == "middle" { 1 } else { 0 });
    win.set_gesture_min_dist_str(mg.min_distance_px.to_string().into());
    win.set_gesture_act_r(gesture_action_to_idx(get("R")));
    win.set_gesture_act_l(gesture_action_to_idx(get("L")));
    win.set_gesture_act_u(gesture_action_to_idx(get("U")));
    win.set_gesture_act_d(gesture_action_to_idx(get("D")));
    win.set_gesture_act_dr(gesture_action_to_idx(get("DR")));
}

fn apply_refreshed_vocab(g: &mut SettingsInner, vocab: Vec<VocabEntry>) {
    if g.review.total > 0 {
        let vocab_map: HashMap<&str, &VocabEntry> =
            vocab.iter().map(|v| (v.word.as_str(), v)).collect();
        let prev_front = g.review.queue.first().map(|c| c.word.clone());
        g.review.queue.retain_mut(|card| {
            if let Some(fresh) = vocab_map.get(card.word.as_str()).copied() {
                *card = fresh.clone();
                true
            } else {
                false
            }
        });
        g.review.weak_set.retain(|w| vocab_map.contains_key(w.as_str()));
        g.review.total = g.review.mastered + g.review.queue.len();
        let new_front = g.review.queue.first().map(|c| c.word.as_str());
        if new_front != prev_front.as_deref() {
            g.review.revealed = false;
        }
        if g.review.queue.is_empty() {
            if g.review.mastered > 0 {
                g.review.done = true;
            } else {
                g.review.total = 0;
                g.review.done = false;
            }
        }
    }
    g.vocab = vocab;
}

fn refresh_vocab_async(win: &SettingsWindow, inner: Arc<Mutex<SettingsInner>>) {
    let weak = win.as_weak();
    hoverdict_core::runtime::spawn(async move {
        let vocab = controller::get_vocab().await;
        if let Ok(mut g) = inner.lock() {
            apply_refreshed_vocab(&mut g, vocab);
        }
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                sync_vocab_ui(&w, &inner);
                sync_review_ui(&w, &inner);
            }
        });
    });
}

fn refresh_history_async(win: &SettingsWindow, inner: Arc<Mutex<SettingsInner>>) {
    let weak = win.as_weak();
    hoverdict_core::runtime::spawn(async move {
        let epoch = controller::history_epoch();
        let history = controller::get_query_history().await;
        if let Ok(mut g) = inner.lock() {
            if epoch == controller::history_epoch() {
                g.history = history;
            }
        }
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                sync_history_ui(&w, &inner);
            }
        });
    });
}

fn refresh_vocab_history_async(win: &SettingsWindow, inner: Arc<Mutex<SettingsInner>>) {
    let weak = win.as_weak();
    hoverdict_core::runtime::spawn(async move {
        let epoch = controller::history_epoch();
        let (vocab, history) = tokio::join!(controller::get_vocab(), controller::get_query_history());
        if let Ok(mut g) = inner.lock() {
            apply_refreshed_vocab(&mut g, vocab);
            if epoch == controller::history_epoch() {
                g.history = history;
            }
        }
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                sync_vocab_and_history_ui(&w, &inner);
                sync_review_ui(&w, &inner);
            }
        });
    });
}

fn sync_vocab_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let vq = win.get_vocab_search().to_lowercase();
    let total = g.vocab.len();
    win.set_vocab_total(total as i32);

    let limit = g.vocab_display_limit.max(200);
    let mut matched_total = 0usize;
    let mut vrows: Vec<VocabRowItem> = Vec::with_capacity(limit.min(total));
    for v in &g.vocab {
        let is_match = vq.is_empty()
            || v.word.to_lowercase().contains(&vq)
            || v.meaning.to_lowercase().contains(&vq);
        if !is_match {
            continue;
        }
        matched_total += 1;
        if vrows.len() < limit {
            vrows.push(VocabRowItem {
                word: v.word.clone().into(),
                phonetic: v.phonetic.clone().into(),
                meaning: v.meaning.clone().into(),
                review_count: v.review_count as i32,
            });
        }
    }
    let shown = vrows.len();
    win.set_vocab_has_more(shown < matched_total);
    let summary = if !vq.is_empty() {
        format!("共 {total} 条 · 匹配 {matched_total} 条 · 已显示 {shown} 条")
    } else if shown < matched_total {
        format!("共 {total} 条 · 已显示 {shown} 条")
    } else {
        String::new()
    };
    win.set_vocab_count_summary(summary.into());
    win.set_vocab_rows(ModelRc::from(Rc::new(VecModel::from(vrows))));
}

fn sync_history_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let hq = win.get_history_search().to_lowercase();
    win.set_history_total(g.history.len() as i32);

    let hrows: Vec<HistoryRowItem> = g
        .history
        .iter()
        .filter(|h| {
            hq.is_empty()
                || h.text.to_lowercase().contains(&hq)
                || h.summary.to_lowercase().contains(&hq)
        })
        .take(200)
        .map(|h| {
            let preview: String = h.text.chars().take(60).collect();
            HistoryRowItem {
                text: h.text.clone().into(),
                preview: preview.into(),
                summary: h.summary.clone().into(),
            }
        })
        .collect();
    win.set_history_rows(ModelRc::from(Rc::new(VecModel::from(hrows))));
}

fn sync_vocab_and_history_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    sync_vocab_ui(win, inner);
    sync_history_ui(win, inner);
}

fn rebuild_review_queue(
    win: &SettingsWindow,
    inner: &Arc<Mutex<SettingsInner>>,
    only_weak: bool,
) {
    let scope = win.get_review_scope();
    let order = win.get_review_order();
    if let Ok(mut g) = inner.lock() {
        let mut pool: Vec<VocabEntry> = if only_weak {
            g.vocab
                .iter()
                .filter(|v| g.review.weak_set.contains(&v.word))
                .cloned()
                .collect()
        } else if scope == 1 {
            g.vocab
                .iter()
                .filter(|v| v.review_count < 3)
                .cloned()
                .collect()
        } else {
            g.vocab.clone()
        };

        if order == 0 {
            pool.sort_by_key(|v| (v.review_count, v.updated_at));
        } else {
            // Deterministic lightweight Fisher-Yates using monotonic clock seed
            let mut seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as u64)
                .unwrap_or(0x9e37_79b9);
            for i in (1..pool.len()).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let j = (seed as usize) % (i + 1);
                pool.swap(i, j);
            }
        }

        let total = pool.len();
        g.review = ReviewState {
            queue: pool,
            weak_set: HashSet::new(),
            total,
            mastered: 0,
            again_count: 0,
            revealed: false,
            done: false,
        };
    }
    sync_review_ui(win, inner);
}

fn sync_review_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let r = &g.review;
    if r.total == 0 {
        win.set_review_empty(true);
        win.set_review_done(false);
        return;
    }
    win.set_review_empty(false);
    if r.done || r.queue.is_empty() {
        win.set_review_done(true);
        win.set_review_done_title(format!("本轮 {} 个生词已完成复习", r.mastered).into());
        win.set_review_done_sub(
            format!("重来 {} 次 · 不熟词 {} 个", r.again_count, r.weak_set.len()).into(),
        );
        win.set_review_weak_count(r.weak_set.len() as i32);
        return;
    }
    win.set_review_done(false);
    win.set_review_revealed(r.revealed);
    win.set_review_remaining(r.queue.len() as i32);
    win.set_review_progress((r.mastered as f32) / (r.total.max(1) as f32));
    if let Some(card) = r.queue.first() {
        win.set_review_stats(
            format!(
                "进度 {} / {} · 剩余 {} · 已复习 {} 次",
                r.mastered + 1,
                r.total,
                r.queue.len(),
                card.review_count
            )
            .into(),
        );
        if win.get_review_mode() == 0 {
            win.set_review_front_main(card.word.clone().into());
            win.set_review_front_sub(card.phonetic.clone().into());
            win.set_review_back_main(card.meaning.clone().into());
        } else {
            win.set_review_front_main(card.meaning.clone().into());
            win.set_review_front_sub(String::new().into());
            let back = if card.phonetic.is_empty() {
                card.word.clone()
            } else {
                format!("{}  {}", card.word, card.phonetic)
            };
            win.set_review_back_main(back.into());
        }
    }
}

fn format_bytes_human(bytes: u64) -> String {
    if bytes == 0 {
        return "未下载".into();
    }
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.0} KB", (bytes as f64 / 1024.0).max(1.0))
    }
}

fn sync_ocr_config_to_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let o = &g.cfg.ocr;
    win.set_ocr_overlay_engine_idx(if o.overlay.uses_ppocr() { 1 } else { 0 });
    win.set_ocr_overlay_det_idx(if o.overlay.det_model == PPOCR_DET_SMALL { 1 } else { 0 });
    win.set_ocr_overlay_rec_idx(if o.overlay.rec_model == PPOCR_REC_TINY { 0 } else { 1 });

    win.set_ocr_snip_engine_idx(if o.snip_text.uses_ppocr() { 1 } else { 0 });
    win.set_ocr_snip_det_idx(if o.snip_text.det_model == PPOCR_DET_SMALL { 1 } else { 0 });
    win.set_ocr_snip_rec_idx(if o.snip_text.rec_model == PPOCR_REC_TINY { 0 } else { 1 });

    win.set_ocr_hover_engine_idx(if o.hover.uses_ppocr() { 1 } else { 0 });
    win.set_ocr_hover_det_idx(if o.hover.det_model == PPOCR_DET_SMALL { 1 } else { 0 });
    win.set_ocr_hover_rec_idx(if o.hover.rec_model == PPOCR_REC_SMALL { 1 } else { 0 });

    let mode_idx = |mode: &str| match mode {
        "display" => 1,
        "display_inline" => 2,
        _ => 0,
    };
    win.set_formula_overlay_idx(mode_idx(&o.formula_overlay));
    win.set_formula_snip_idx(mode_idx(&o.formula_snip));
    win.set_ocr_cpu_threads_idx(match o.cpu_threads {
        2 => 1,
        4 => 2,
        6 => 3,
        8 => 4,
        _ => 0,
    });
    win.set_ocr_idle_unload_idx(match o.idle_unload_secs {
        hoverdict_core::core::config::OCR_IDLE_UNLOAD_IMMEDIATE => 0,
        15 => 1,
        30 => 2,
        60 => 3,
        120 => 4,
        600 => 6,
        0 => 7,
        _ => 5,
    });
    win.set_ocr_mirror_idx(if o.download_mirror == "huggingface" { 1 } else { 0 });
}

fn poll_ocr_progress(weak: slint::Weak<SettingsWindow>, inner: Arc<Mutex<SettingsInner>>) {
    slint::Timer::single_shot(Duration::from_millis(180), move || {
        let Some(win) = weak.upgrade() else { return };
        if inner.lock().is_ok_and(|mut g| {
            g.ocr_poll_scheduled = g.ocr_jobs > 0;
            g.ocr_poll_scheduled
        }) {
            render_ocr_snapshot(&win, &inner);
            poll_ocr_progress(weak, inner);
        }
    });
}

fn sync_ocr_storage_ui(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    {
        let Ok(mut g) = inner.lock() else { return };
        if g.ocr_scan_running {
            g.ocr_scan_again = true;
            return;
        }
        g.ocr_scan_running = true;
    }
    let weak = win.as_weak();
    let inner = Arc::clone(inner);
    hoverdict_core::runtime::spawn(async move {
        let result = tokio::task::spawn_blocking(controller::get_ocr_storage_status).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(win) = weak.upgrade() else { return };
            let again = {
                let Ok(mut g) = inner.lock() else { return };
                g.ocr_scan_running = false;
                if let Ok(st) = result { g.ocr_snapshot = Some(st); }
                std::mem::take(&mut g.ocr_scan_again)
            };
            if again {
                sync_ocr_storage_ui(&win, &inner);
            } else {
                render_ocr_snapshot(&win, &inner);
            }
        });
    });
}

fn render_ocr_snapshot(win: &SettingsWindow, inner: &Arc<Mutex<SettingsInner>>) {
    let Ok(g) = inner.lock() else { return };
    let Some(mut st) = g.ocr_snapshot.clone() else { return };
    let o = &g.cfg.ocr;
    let installed = |id: &str| st.components.iter().any(|c| c.id == id && c.installed);
    let ready = |det: &str, rec: &str| st.runtime_installed && installed(det) && installed(rec);
    let ov_ready = ready(&o.overlay.det_model, &o.overlay.rec_model);
    let sn_ready = ready(&o.snip_text.det_model, &o.snip_text.rec_model);
    let hv_ready = ready(&o.hover.det_model, &o.hover.rec_model);
    let jobs = g.ocr_jobs;
    drop(g);
    st.refresh_progress();
    st.any_downloading |= jobs != 0;

    win.set_formula_ready(st.runtime_installed && st.components.iter().any(|c| {
        c.id == hoverdict_core::platform::ocr::ppocr::COMP_MFD && c.installed
    }));
    win.set_ocr_overlay_ready(ov_ready);
    win.set_ocr_snip_ready(sn_ready);
    win.set_ocr_hover_ready(hv_ready);
    win.set_ocr_storage_dir(st.root_dir.into());
    win.set_ocr_total_size_label(if st.total_bytes == 0 {
        "未下载".into()
    } else {
        format!("已占 {}", format_bytes_human(st.total_bytes)).into()
    });
    win.set_ocr_download_busy(st.any_downloading);

    let items: Vec<OcrComponentItem> = st
        .components
        .into_iter()
        .map(|c| OcrComponentItem {
            id: c.id.into(),
            name: c.name.into(),
            desc: c.desc.into(),
            approx_size: c.approx_size.into(),
            installed: c.installed,
            size_label: format_bytes_human(c.size_bytes).into(),
            pending_delete: c.pending_delete,
            downloading: c.downloading,
            download_progress: c.download_progress,
            download_text: c.download_text.into(),
        })
        .collect();
    win.set_ocr_components(ModelRc::from(Rc::new(VecModel::from(items))));
}

#[cfg(test)]
mod tests {
    use super::{format_captured_hotkey, physical_modifiers, hotkey_label};

    #[test]
    fn mac_shortcuts_use_physical_modifiers_without_changing_storage() {
        for (mac, expected, label) in [
            (true, "Shift+Super+Z", "⇧ ⌘ Z"),
            (false, "Ctrl+Shift+Z", "Ctrl+Shift+Z"),
        ] {
            let (ctrl, meta) = physical_modifiers(true, false, mac);
            let spec = format_captured_hotkey(2, "z", ctrl, false, true, meta).unwrap();
            assert_eq!(spec, expected);
            assert_eq!(hotkey_label(&spec, mac), label);
        }
        assert_eq!(physical_modifiers(false, true, true), (true, false));
        assert_eq!(hotkey_label("Ctrl+Alt+T", true), "⌃ ⌥ T");
    }

    #[test]
    fn format_captured_hotkey_ignores_slint_modifier_codes_and_supports_single_keys() {
        // Slint encodes Key.Shift=0x10, Key.Control=0x11, Key.Alt=0x12, Key.Meta=0x13:
        // pressing bare Ctrl must NEVER produce "Ctrl+Q"!
        assert_eq!(
            format_captured_hotkey(1, "\u{0011}", true, false, false, false),
            None
        );
        assert_eq!(
            format_captured_hotkey(1, "\u{0012}", false, true, false, false),
            None
        );
        // Single alphanumeric key allowed for translate_selection (idx=1), rejected for others
        assert_eq!(
            format_captured_hotkey(1, "q", false, false, false, false),
            Some("Q".into())
        );
        assert_eq!(
            format_captured_hotkey(0, "q", false, false, false, false),
            None
        );
        // Function keys allowed as single key on all slots
        assert_eq!(
            format_captured_hotkey(0, "\u{f705}", false, false, false, false),
            Some("F2".into())
        );
        // Regular combo works normally
        assert_eq!(
            format_captured_hotkey(0, "n", true, true, false, false),
            Some("Ctrl+Alt+N".into())
        );
    }
}
