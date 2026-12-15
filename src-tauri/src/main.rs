#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod core;
mod flows;
mod platform;
mod services;
mod state;
mod window;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, WindowEvent};

use crate::core::cache::{
    purge_temp_files, purge_tts_disk_cache, INTERNAL_CLICK_TTL, JANITOR_INITIAL_DELAY,
    JANITOR_INTERVAL,
};
use crate::core::config::AppConfig;
use crate::core::sync::LockExt;
use crate::flows::{
    handle_action, handle_dismiss, handle_hover_trigger, handle_outside_click,
    handle_overlay_peek, handle_selection_gesture, handle_selection_hotkey_tap,
};
#[cfg(target_os = "linux")]
use crate::platform::hotkeys::{has_evdev_access, sync_gnome_hotkeys};
use crate::platform::hotkeys::{
    set_hotkey_recording, start_input_listener, InputAction, ListenerConfig,
};
use crate::platform::ipc;
use crate::platform::screencast::SilentCapturer;
#[cfg(target_os = "linux")]
use crate::platform::selection;
use crate::platform::send_notification;
use crate::services::ServiceEngine;
use crate::state::{AppState, PendingSelection};
use crate::window::{
    configure_popup_window, hide_mini, save_window_geom, show_managed_window, toggle_mini,
};

// ---- CLI --ctl mode (<2ms fast IPC) ----
fn try_handle_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--ctl" {
        let action = args[2].as_str();
        let text = if args.len() > 3 {
            Some(args[3..].join(" "))
        } else {
            None
        };
        if action == "quit" {
            return Some(if ipc::send_command("quit", None) { 0 } else { 1 });
        }
        if !ipc::is_instance_running() {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe)
                    .arg("--hidden")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                for _ in 0..40 {
                    std::thread::sleep(Duration::from_millis(80));
                    if ipc::is_instance_running() {
                        break;
                    }
                }
            }
        }
        return Some(if ipc::send_command(action, text.as_deref()) {
            0
        } else {
            1
        });
    }
    None
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("unnamed");
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".into());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(|s| s.as_str()))
            .unwrap_or("non-string panic payload");
        crate::core::log::error(
            "panic",
            &format!("thread={thread_name} at={loc} msg={payload}"),
        );
        default_hook(info);
    }));
}

fn main() {
    install_panic_hook();

    if let Some(code) = try_handle_cli() {
        std::process::exit(code);
    }

    let args: Vec<String> = std::env::args().collect();
    let start_hidden = args.iter().any(|a| a == "--hidden");
    let updated_open_ver: Option<String> = args
        .windows(2)
        .find(|w| w[0] == "--updated")
        .map(|w| w[1].clone());
    let updated_silent_ver: Option<String> = args
        .windows(2)
        .find(|w| w[0] == "--updated-silent")
        .map(|w| w[1].clone());
    let just_updated_any = updated_open_ver.is_some() || updated_silent_ver.is_some();

    if ipc::is_instance_running() {
        let _ = ipc::send_command("show_mini", None);
        return;
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("GDK_BACKEND").is_none() && std::env::var_os("DISPLAY").is_some() {
            std::env::set_var("GDK_BACKEND", "x11");
        }
        if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }

    let cfg = AppConfig::load();
    crate::core::log::set_enabled(cfg.enable_debug_log);
    let auto_update_enabled = cfg.auto_update;
    let start_hidden = start_hidden || cfg.start_hidden;
    let exe_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "hoverdict".into());

    let listener_cfg = Arc::new(Mutex::new(ListenerConfig {
        hotkeys: cfg.effective_hotkeys(),
        enable_mouse_selection: cfg.selection_popup_enabled() || cfg.selection_hotkey_enabled(),
        enable_hover_lookup: cfg.enable_hover_lookup,
        hover_modifier: cfg.hover_lookup_modifier.clone(),
        hover_delay_ms: cfg.hover_lookup_delay_ms,
    }));

    let initial_sc_token = crate::core::config::load_screencast_token(&cfg.screencast_restore_token);
    let state = AppState {
        capturer: Arc::new(SilentCapturer::new(initial_sc_token)),
        engine: Arc::new(ServiceEngine::new(&cfg.proxy_mode, &cfg.proxy_url)),
        config: Mutex::new(Arc::new(cfg)),
        listener_cfg: listener_cfg.clone(),
        query_seq: AtomicU64::new(0),
        hover_seq: AtomicU64::new(0),
        overlay_seq: AtomicU64::new(0),
        geom_save_gen: AtomicU64::new(0),
        mini_pinned: AtomicBool::new(false),
        overlay_pinned: AtomicBool::new(false),
        hover_card_hovered: AtomicBool::new(false),
        ocr_capturing: AtomicBool::new(false),
        selection_probe_inflight: AtomicBool::new(false),
        mini_shown_at: Mutex::new(Instant::now() - Duration::from_secs(10)),
        mini_geom_at: Mutex::new(Instant::now() - Duration::from_secs(10)),
        internal_clicks: Mutex::new(HashMap::new()),
        pending_selection: Mutex::new(PendingSelection::None),
        last_primary_text: Mutex::new(String::new()),
        last_selection_gesture_at: Mutex::new(Instant::now() - Duration::from_secs(60)),
        snip_data_urls: Mutex::new(Vec::new()),
        snip_geoms: Mutex::new(HashMap::new()),
        snip_tx: Mutex::new(None),
        active_query_tasks: Mutex::new(Vec::new()),
        latest_hover_state: Mutex::new(None),
        latest_overlay_state: Mutex::new(None),
        latest_overlay_blocks: Mutex::new(Vec::new()),
        just_updated_version: Mutex::new(updated_open_ver.clone()),
        exe_path,
    };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            commands::get_theme,
            commands::get_config,
            commands::get_service_catalog,
            commands::resolve_service_icons,
            commands::save_config,
            commands::test_service,
            commands::start_translate,
            commands::translate_single_service,
            commands::copy_text,
            commands::speak_text,
            commands::trigger_ocr,
            commands::open_window,
            commands::hide_window,
            commands::resize_mini_height,
            commands::resize_hover_height,
            commands::set_mini_pinned,
            commands::set_overlay_pinned,
            commands::set_hover_card_hovered,
            commands::set_hotkey_recording,
            commands::list_running_apps,
            commands::get_snip_image,
            commands::show_snip_window,
            commands::finish_snip,
            commands::mark_internal_click,
            commands::pop_button_clicked,
            commands::fetch_service_icon,
            commands::get_log_info,
            commands::clear_log,
            commands::get_app_version,
            commands::take_just_updated,
            commands::check_update,
            commands::apply_update,
            commands::authorize_screencast,
            commands::can_reauth_screencast,
            commands::hover_lookup_word,
            commands::get_vocab,
            commands::is_vocab_saved,
            commands::toggle_vocab,
            commands::delete_vocab,
            commands::bump_vocab_review,
            commands::export_vocab,
            commands::get_query_history,
            commands::record_query_history,
            commands::clear_query_history,
            commands::get_hover_snapshot,
            commands::get_overlay_snapshot,
        ])
        .on_window_event(|win, event| {
            let label = win.label().to_string();
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    if label.starts_with("snip") {
                        let st = win.app_handle().state::<AppState>();
                        if let Some(tx) = st
                            .snip_tx
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take()
                        {
                            let _ = tx.send(None);
                        }
                        return;
                    }
                    if label == "settings" {
                        set_hotkey_recording(false);
                        // Allow settings window to close and release its WebView2 process
                        return;
                    }
                    if label == "overlay" {
                        let st = win.app_handle().state::<AppState>();
                        st.overlay_pinned.store(false, Ordering::SeqCst);
                        *st.latest_overlay_state.lock_safe() = None;
                        st.latest_overlay_blocks.lock_safe().clear();
                        return;
                    }
                    api.prevent_close();
                    if label == "mini" {
                        let st = win.app_handle().state::<AppState>();
                        if let Some(wv) = win.app_handle().get_webview_window("mini") {
                            hide_mini(&wv, &st);
                            return;
                        }
                    }
                    let _ = win.hide();
                }
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                    if label == "mini" {
                        let st = win.app_handle().state::<AppState>();
                        if let Ok(mut t) = st.mini_geom_at.try_lock() {
                            *t = Instant::now();
                        }
                        if let Some(wv) = win.app_handle().get_webview_window("mini") {
                            save_window_geom(win.app_handle(), &wv, &st, "mini", false);
                        }
                    }
                }
                WindowEvent::Focused(false) => {
                    if label == "settings" {
                        set_hotkey_recording(false);
                    }
                    if label == "mini" {
                        let st = win.app_handle().state::<AppState>();
                        let pinned = st.mini_pinned.load(Ordering::SeqCst);
                        let shown_age = st
                            .mini_shown_at
                            .try_lock()
                            .map(|t| t.elapsed())
                            .unwrap_or_default();
                        let geom_age = st
                            .mini_geom_at
                            .try_lock()
                            .map(|t| t.elapsed())
                            .unwrap_or_default();
                        let auto_hide = st
                            .config
                            .try_lock()
                            .map(|c| c.mini_auto_hide)
                            .unwrap_or(true);
                        if auto_hide
                            && !pinned
                            && shown_age > Duration::from_millis(650)
                            && geom_age > Duration::from_millis(650)
                        {
                            if let Some(wv) = win.app_handle().get_webview_window("mini") {
                                hide_mini(&wv, &st);
                            }
                        }
                    }
                }
                _ => {}
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();

            if let Some(w) = app.get_webview_window("mini") {
                crate::window::apply_native_win_icon(&w);
            }
            for lbl in ["pop", "hover", "overlay"] {
                if let Some(w) = app.get_webview_window(lbl) {
                    configure_popup_window(&w);
                }
            }

            let m_mini = MenuItem::with_id(app, "show_mini", "显示翻译窗口", true, None::<&str>)?;
            let m_sel =
                MenuItem::with_id(app, "translate_selection", "翻译选中文字", true, None::<&str>)?;
            let m_ocr = MenuItem::with_id(app, "ocr_translate", "OCR 截图翻译", true, None::<&str>)?;
            let m_set = MenuItem::with_id(app, "settings", "设置", true, None::<&str>)?;
            let m_quit = MenuItem::with_id(app, "quit", "退出 HoverDict", true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            #[cfg(target_os = "linux")]
            let menu = if !has_evdev_access() {
                let m_perm = MenuItem::with_id(
                    app,
                    "grant_input_perm",
                    "授权悬停取词权限 (input 组)",
                    true,
                    None::<&str>,
                )?;
                Menu::with_items(
                    app,
                    &[&m_mini, &sep1, &m_sel, &m_ocr, &m_perm, &sep2, &m_set, &m_quit],
                )?
            } else {
                Menu::with_items(app, &[&m_mini, &sep1, &m_sel, &m_ocr, &sep2, &m_set, &m_quit])?
            };
            #[cfg(not(target_os = "linux"))]
            let menu =
                Menu::with_items(app, &[&m_mini, &sep1, &m_sel, &m_ocr, &sep2, &m_set, &m_quit])?;

            let _tray = TrayIconBuilder::new()
                .icon(
                    app.default_window_icon()
                        .ok_or("missing default window icon")?
                        .clone(),
                )
                .menu(&menu)
                .tooltip("HoverDict")
                .on_menu_event(|app, event| {
                    handle_action(app, event.id.as_ref(), None);
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_mini(tray.app_handle());
                    }
                })
                .build(app)?;

            let h_ipc = handle.clone();
            ipc::start_server(move |action, payload| {
                handle_action(&h_ipc, &action, payload);
            });

            let h_ev = handle.clone();
            start_input_listener(listener_cfg, move |ev| {
                let app_c = h_ev.clone();
                match ev {
                    InputAction::Hotkey(act) => handle_action(&app_c, &act, None),
                    InputAction::SelectionHotkeyTap => handle_selection_hotkey_tap(app_c),
                    InputAction::SelectionGesture {
                        is_multi_click,
                        started_on_text,
                        drag_span,
                    } => handle_selection_gesture(app_c, is_multi_click, started_on_text, drag_span),
                    InputAction::HoverTrigger => handle_hover_trigger(app_c),
                    InputAction::HoverRelease => {
                        let _ = app_c.emit_to("hover", "hover-release", ());
                    }
                    InputAction::OverlayPeek(peeking) => handle_overlay_peek(app_c, peeking),
                    InputAction::OutsideClick => handle_outside_click(app_c),
                    InputAction::Dismiss => handle_dismiss(app_c),
                }
            });

            // Background warmup (GNOME hotkeys, TLS pool, OCR prewarm)
            let h_pw = handle.clone();
            tauri::async_runtime::spawn(async move {
                #[cfg(target_os = "linux")]
                {
                    let (hotkeys_snap, exe_path_snap) = {
                        let st = h_pw.state::<AppState>();
                        let hk = st.config.lock_safe().effective_hotkeys();
                        (hk, st.exe_path.clone())
                    };
                    let _ = tokio::task::spawn_blocking(move || {
                        if crate::platform::desktop_env() == "gnome" {
                            let _ = sync_gnome_hotkeys(&hotkeys_snap, &exe_path_snap);
                        }
                        if !has_evdev_access() {
                            send_notification(
                                "HoverDict 提示",
                                "当前用户无 /dev/input 权限：划词翻译与快捷键已可用；如需悬停取词，请在托盘菜单点击「授权悬停取词权限」",
                            );
                        }
                    })
                    .await;
                }
                #[cfg(target_os = "linux")]
                if let Ok(Some(init_sel)) =
                    tokio::task::spawn_blocking(|| selection::read_passive(None)).await
                {
                    if !init_sel.is_empty() {
                        let st = h_pw.state::<AppState>();
                        let mut prev = st.last_primary_text.lock_safe();
                        if prev.is_empty() {
                            *prev = init_sel;
                        }
                    }
                }
                {
                    let st = h_pw.state::<AppState>();
                    let http = st.engine.http_client();
                    let cfg_snap = st.config_snapshot();
                    let mut warm_urls: Vec<&'static str> = Vec::new();
                    let primary_svc = if cfg_snap.hover_service != "auto" {
                        cfg_snap.hover_service.clone()
                    } else {
                        cfg_snap
                            .service_order
                            .iter()
                            .find(|id| {
                                cfg_snap
                                    .services
                                    .get(*id)
                                    .map(|s| s.enabled)
                                    .unwrap_or(false)
                            })
                            .cloned()
                            .unwrap_or_else(|| "youdao".into())
                    };
                    for svc in [primary_svc.as_str(), "bing_dict", "youdao"] {
                        let url = match svc {
                            "bing_dict" | "bing" => {
                                let ep = cfg_snap
                                    .services
                                    .get(svc)
                                    .map(|s| s.endpoint.as_str())
                                    .unwrap_or("");
                                crate::services::bing::warm_url(ep)
                            }
                            "youdao" => "https://dict.youdao.com/",
                            "google" => "https://translate.googleapis.com/",
                            _ => continue,
                        };
                        if !warm_urls.contains(&url) {
                            warm_urls.push(url);
                        }
                    }
                    for url in warm_urls.into_iter().take(2) {
                        let c = http.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = c.head(url).timeout(Duration::from_secs(4)).send().await;
                        });
                    }
                }
                let _ = tokio::task::spawn_blocking(crate::platform::ocr::prewarm_ocr).await;
            });

            // Periodic cache & temp-file janitor
            let h_janitor = handle.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(JANITOR_INITIAL_DELAY).await;
                let mut ticker = tokio::time::interval(JANITOR_INTERVAL);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    ticker.tick().await;
                    let st = h_janitor.state::<AppState>();
                    let keep_hover_cache = st.config.lock_safe().keep_hover_cache;
                    if !keep_hover_cache {
                        st.engine.purge_expired_cache();
                    }
                    crate::services::bing::purge_expired_creds().await;
                    st.capturer.purge_stale_frame();
                    {
                        let mut clicks = st.internal_clicks.lock_safe();
                        clicks.retain(|_, ts| ts.elapsed() < INTERNAL_CLICK_TTL);
                    }
                    {
                        let mut pending = st.pending_selection.lock_safe();
                        if pending.is_expired() {
                            *pending = PendingSelection::None;
                        }
                    }
                    let _ = tokio::task::spawn_blocking(move || {
                        // Always enforce TTS disk cache bounds even when hover word cache is preserved
                        purge_tts_disk_cache();
                        purge_temp_files();
                    })
                    .await;
                }
            });

            if let Some(ver) = updated_open_ver.clone() {
                send_notification("HoverDict 更新完成", &format!("已成功更新至 v{ver}"));
                let h_upd = handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    show_managed_window(&h_upd, "settings");
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let _ = h_upd.emit_to("settings", "updated-notice", ver);
                });
            } else if let Some(ver) = updated_silent_ver.clone() {
                send_notification("HoverDict 已自动更新", &format!("当前已是最新版本 v{ver}"));
            } else if auto_update_enabled && !just_updated_any {
                let h_auto = handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(8)).await;
                    let http = h_auto.state::<AppState>().engine.http_client();
                    if let Ok(res) =
                        crate::core::updater::download_and_apply_update(&http, false).await
                    {
                        if res.status == "updating" {
                            tokio::time::sleep(Duration::from_millis(350)).await;
                            h_auto.state::<AppState>().capturer.stop();
                            let _ = std::fs::remove_file(crate::core::config::runtime_socket_path());
                            h_auto.exit(0);
                        }
                    }
                });
            }

            if !start_hidden && updated_open_ver.is_none() {
                show_managed_window(&handle, "mini");
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error running HoverDict");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::lang::{detect_language, resolve_target_language};
    use crate::platform::hotkeys::check_hotkey_conflicts;

    #[test]
    fn test_lang_detect_and_target() {
        assert_eq!(detect_language("Hello world"), "en");
        assert_eq!(detect_language("你好世界"), "zh-CN");
        assert_eq!(detect_language("こんにちは"), "ja");
        assert_eq!(resolve_target_language("en", "auto"), "zh-CN");
        assert_eq!(resolve_target_language("zh-CN", "auto"), "en");
    }

    #[test]
    fn test_hotkey_accel_and_conflict() {
        assert_eq!(
            crate::platform::hotkeys::to_gnome_accel("Ctrl+Alt+Shift+S"),
            "<Control><Alt><Shift>s"
        );
        let mut hk = HashMap::new();
        hk.insert("toggle_mini".into(), "Ctrl+Alt+T".into());
        hk.insert("ocr_translate".into(), "Ctrl+Alt+T".into());
        let conflicts = check_hotkey_conflicts(&hk);
        assert!(conflicts.iter().any(|c| c.contains("重复")));
        assert_eq!(crate::platform::hotkeys::pure_modifier_hotkey("Ctrl"), Some("ctrl"));
        assert_eq!(crate::platform::hotkeys::pure_modifier_hotkey("Alt"), Some("alt"));
        assert_eq!(crate::platform::hotkeys::pure_modifier_hotkey("Ctrl+D"), None);
    }

    #[test]
    fn test_ocr_clean() {
        assert_eq!(crate::platform::ocr::clean_ocr_text("你 好 世 界"), "你好世界");
    }
}
