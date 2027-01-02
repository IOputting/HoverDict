#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod tray;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoverdict_core::core::cache::{
    purge_temp_files, purge_tts_disk_cache, INTERNAL_CLICK_TTL, JANITOR_INITIAL_DELAY,
    JANITOR_INTERVAL,
};
use hoverdict_core::core::config::AppConfig;
use hoverdict_core::flows::{
    handle_action, handle_dismiss, handle_hover_trigger, handle_mouse_gesture,
    handle_outside_click, handle_overlay_peek, handle_scroll_wheel, handle_selection_gesture,
    handle_selection_hotkey_tap,
};
#[cfg(target_os = "linux")]
use hoverdict_core::platform::hotkeys::{has_evdev_access, sync_gnome_hotkeys};
use hoverdict_core::platform::hotkeys::{start_input_listener, InputAction, ListenerConfig};
use hoverdict_core::platform::ipc;
use hoverdict_core::platform::screencast::SilentCapturer;
#[cfg(target_os = "linux")]
use hoverdict_core::platform::selection;
use hoverdict_core::platform::send_notification;
use hoverdict_core::services::ServiceEngine;
use hoverdict_core::state::AppState;
use hoverdict_core::ui_host::{AppContext, UiEvent, WindowId};
use hoverdict_ui_slint::{init_slint_backend, run_event_loop_until_quit, SlintHost};

// ---- CLI --ctl mode (fast local IPC) ----
fn try_handle_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && args[1] == "--version" {
        println!("HoverDict {} {}", env!("CARGO_PKG_VERSION"),
            hoverdict_core::core::updater::BUILD_COMMIT);
        return Some(0);
    }
    #[cfg(unix)]
    if args.len() == 3 && args[1] == "--hoverdict-purge-referenced-credentials" {
        return Some(match hoverdict_core::core::secrets::purge_referenced_credentials(
            std::path::Path::new(&args[2]),
        ) {
            Ok(()) => 0,
            Err(e) => { eprintln!("Keyring cleanup failed: {e}"); 1 }
        });
    }
    if args.get(1).is_some_and(|s| s == "--ctl") {
        if args.len() < 3 {
            eprintln!("--ctl requires an action");
            return Some(2);
        }
        let action = args[2].as_str();
        let text = if args.len() > 3 {
            Some(args[3..].join(" "))
        } else {
            None
        };
        if let Err(reason) = ipc::validate_command(action, text.as_deref()) {
            eprintln!("--ctl: {reason}");
            return Some(2);
        }
        if matches!(action.trim(), "quit" | "ping") {
            return Some(if ipc::send_command(action.trim(), None) { 0 } else { 1 });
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
        hoverdict_core::core::log::error(
            "panic",
            &format!("thread={thread_name} at={loc} msg={payload}"),
        );
        default_hook(info);
    }));
}

fn spawn_input_listener(ctx: Arc<AppContext>, listener_cfg: Arc<Mutex<ListenerConfig>>) {
    start_input_listener(listener_cfg, move |ev| {
        let ctx_c = Arc::clone(&ctx);
        match ev {
            InputAction::Hotkey(act) => handle_action(&ctx_c, &act, None),
            InputAction::SelectionHotkeyTap => handle_selection_hotkey_tap(ctx_c),
            InputAction::SelectionGesture {
                is_multi_click,
                started_on_text,
                drag_span,
                evdev_delta,
            } => handle_selection_gesture(
                ctx_c,
                is_multi_click,
                started_on_text,
                drag_span,
                evdev_delta,
            ),
            InputAction::SelectionSpan(span) => {
                ctx_c.state.selection.record_drag_span(span);
                #[cfg(not(target_os = "linux"))]
                ctx_c.state.selection.record_gesture_anchor((span[2], span[3]));
            }
            #[cfg(target_os = "windows")]
            InputAction::ExternalGestureAnchor(pos) => {
                ctx_c.state.selection.record_gesture_anchor(pos);
            }
            InputAction::HoverTrigger => handle_hover_trigger(ctx_c),
            InputAction::CancelHover => {
                use std::sync::atomic::Ordering;
                if !ctx_c.state.hover.editing.load(Ordering::SeqCst) {
                    hoverdict_core::controller::hide_window(&ctx_c, WindowId::Hover);
                }
            }
            InputAction::HoverRelease => ctx_c.ui.emit(UiEvent::HoverRelease),
            InputAction::OverlayPeek(peeking) => handle_overlay_peek(ctx_c, peeking),
            InputAction::OutsideClick => handle_outside_click(ctx_c),
            InputAction::Dismiss => handle_dismiss(ctx_c),
            InputAction::ScrollWheel => handle_scroll_wheel(ctx_c),
            InputAction::MouseGesture { action, start_pos } => {
                handle_mouse_gesture(ctx_c, action, start_pos)
            }
        }
    });
}

fn spawn_background_prewarm(ctx: Arc<AppContext>) {
    hoverdict_core::runtime::spawn(async move {
        #[cfg(target_os = "linux")]
        {
            let (hotkeys_snap, exe_path_snap) = {
                let hk = ctx.state.config_snapshot().effective_hotkeys();
                (hk, ctx.state.exe_path.clone())
            };
            let _ = tokio::task::spawn_blocking(move || {
                if hoverdict_core::platform::desktop_env() == "gnome" {
                    // Avoid double-firing multi-key shortcuts when evdev already handles them.
                    let empty = std::collections::HashMap::new();
                    let hk_for_gnome = if has_evdev_access() {
                        &empty
                    } else {
                        &hotkeys_snap
                    };
                    let _ = sync_gnome_hotkeys(hk_for_gnome, &exe_path_snap);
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
                ctx.state.selection.set_last_primary_if_empty(init_sel);
            }
        }
        {
            let http = ctx.state.engine.http_client();
            let cfg_snap = ctx.state.config_snapshot();
            let mut warm_urls: Vec<&'static str> = Vec::new();
            let mut candidates: Vec<&str> = Vec::new();
            if cfg_snap.hover_service != "auto"
                && cfg_snap
                    .services
                    .get(&cfg_snap.hover_service)
                    .map(|s| s.enabled)
                    .unwrap_or(false)
            {
                candidates.push(cfg_snap.hover_service.as_str());
            }
            for id in &cfg_snap.service_order {
                if cfg_snap.services.get(id).map(|s| s.enabled).unwrap_or(false)
                    && !candidates.contains(&id.as_str())
                {
                    candidates.push(id.as_str());
                }
            }
            for svc in candidates {
                let url = match svc {
                    "bing_dict" | "bing" => {
                        let ep = cfg_snap
                            .services
                            .get(svc)
                            .map(|s| s.endpoint.as_str())
                            .unwrap_or("");
                        hoverdict_core::services::bing::warm_url(ep)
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
                hoverdict_core::runtime::spawn(async move {
                    let _ = c.head(url).timeout(Duration::from_secs(4)).send().await;
                });
            }
            if let Some(bing_cfg) = cfg_snap.services.get("bing") {
                if bing_cfg.enabled {
                    let c = http.clone();
                    let ep = bing_cfg.endpoint.clone();
                    hoverdict_core::runtime::spawn(async move {
                        hoverdict_core::services::bing::prewarm_creds(&c, &ep).await;
                    });
                }
            }
        }
        let cfg_warm = ctx.state.config_snapshot();
        #[cfg(target_os = "macos")]
        {
            // Schedule independently of OCR prewarm so a stalled Vision helper never blocks startup permission checks.
            hoverdict_core::runtime::spawn(async move {
                let _ = tokio::task::spawn_blocking(check_macos_post_update_permissions).await;
            });
        }
        if cfg_warm.enable_hover_lookup {
            let _ = tokio::task::spawn_blocking(hoverdict_core::platform::ocr::prewarm_ocr).await;
        }
        #[cfg(target_os = "windows")]
        {
            let _ = tokio::task::spawn_blocking(hoverdict_core::platform::selection::prewarm).await;
        }
    });
}

#[cfg(target_os = "macos")]
fn check_macos_post_update_permissions() {
    use hoverdict_core::platform::{hotkeys, screencast, selection};
    let stamp_path = hoverdict_core::core::config::cache_dir().join("macos_last_build");
    let cur_build = format!(
        "{}-{}",
        env!("CARGO_PKG_VERSION"),
        hoverdict_core::core::updater::BUILD_COMMIT
    );
    let prev_build = std::fs::read_to_string(&stamp_path).ok();
    let changed = prev_build
        .as_deref()
        .map(|s| s.trim() != cur_build)
        .unwrap_or(false);
    if changed {
        let ax_ok = selection::ax_granted();
        let cap_ok = screencast::capture_granted();
        let listen_ok = hotkeys::using_key_events();
        hoverdict_core::core::log::info(
            "macos",
            &format!("post-update TCC check: ax={ax_ok} cap={cap_ok} listen={listen_ok}"),
        );
        if !ax_ok || !cap_ok {
            send_notification(
                "HoverDict 更新后需重新授权",
                "检测到应用版本已更新且权限未生效。请打开「设置 → 取词设置 → macOS 权限」按项重置并重新授权，完成后重启应用。",
            );
        }
    }
    let _ = std::fs::write(&stamp_path, &cur_build);
}

fn any_app_window_visible(ctx: &AppContext) -> bool {
    [
        WindowId::Mini,
        WindowId::Settings,
        WindowId::Overlay,
        WindowId::Hover,
        WindowId::Pop,
    ]
    .iter()
    .any(|&id| ctx.ui.is_window_visible(id) && !ctx.ui.is_window_minimized(id))
}

fn spawn_periodic_janitor(ctx: Arc<AppContext>) {
    let state = Arc::clone(&ctx.state);
    let ctx_onnx = Arc::clone(&ctx);
    hoverdict_core::platform::ocr::ppocr::set_immediate_unload(
        state.config_snapshot().ocr.idle_unload_secs
            == hoverdict_core::core::config::OCR_IDLE_UNLOAD_IMMEDIATE,
    );
    hoverdict_core::runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let secs = state.config_snapshot().ocr.idle_unload_secs;
            hoverdict_core::platform::ocr::ppocr::set_immediate_unload(
                secs == hoverdict_core::core::config::OCR_IDLE_UNLOAD_IMMEDIATE,
            );
            if secs != 0 && hoverdict_core::platform::ocr::ppocr::has_loaded_sessions() {
                let unloaded = tokio::task::spawn_blocking(move || {
                    hoverdict_core::platform::ocr::ppocr::unload_if_idle(secs)
                })
                .await
                .unwrap_or(false);
                if unloaded {
                    ctx_onnx.state.note_activity();
                    if !any_app_window_visible(&ctx_onnx)
                        && ctx_onnx.state.try_claim_idle_trim(Duration::from_secs(5))
                    {
                        let _ = tokio::task::spawn_blocking(
                            hoverdict_ui_slint::trim_process_working_set,
                        )
                        .await;
                    }
                }
            }
        }
    });
    hoverdict_core::runtime::spawn(async move {
        tokio::time::sleep(JANITOR_INITIAL_DELAY).await;
        let mut ticker = tokio::time::interval(JANITOR_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            ctx.state.engine.purge_expired_cache();
            hoverdict_core::services::bing::purge_expired_creds().await;
            ctx.state.capturer.purge_stale_frame();
            ctx.state.purge_expired_internal_clicks(INTERNAL_CLICK_TTL);
            ctx.state.selection.purge_expired_pending();
            let keep_hover = ctx.state.config_snapshot().keep_hover_cache;
            let any_visible = any_app_window_visible(&ctx);
            let should_trim =
                !any_visible && ctx.state.try_claim_idle_trim(Duration::from_secs(10));
            let _ = tokio::task::spawn_blocking(move || {
                if keep_hover {
                    hoverdict_core::core::cache::purge_expired_hover_cache();
                } else {
                    hoverdict_core::core::cache::unload_hover_word_cache();
                }
                purge_tts_disk_cache();
                purge_temp_files();
                if should_trim {
                    hoverdict_ui_slint::trim_process_working_set();
                }
            })
            .await;
        }
    });
}

fn handle_post_update_launch(
    ctx: &Arc<AppContext>,
    updated_open_ver: Option<String>,
    updated_silent_ver: Option<String>,
    auto_update_enabled: bool,
) {
    if let Some(ver) = updated_open_ver {
        send_notification("HoverDict 更新完成", &format!("已成功更新至 v{ver}"));
        let ctx_u = Arc::clone(ctx);
        hoverdict_core::runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            ctx_u.ui.show_managed_window(WindowId::Settings);
        });
    } else if let Some(ver) = updated_silent_ver {
        send_notification("HoverDict 已自动更新", &format!("当前已是最新版本 v{ver}"));
    } else if auto_update_enabled {
        let ctx_a = Arc::clone(ctx);
        hoverdict_core::runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(8)).await;
            let http = ctx_a.state.engine.http_client();
            if let Ok(res) =
                hoverdict_core::core::updater::download_and_apply_update(&http, false).await
            {
                if res.status == "updating" {
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    ctx_a.shutdown_and_quit();
                }
            }
        });
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--watch-app-update")) {
        if let Err(error) = hoverdict_core::core::updater::watch_app_update() {
            send_notification("HoverDict 更新未完成", &error);
            std::process::exit(1);
        }
        return;
    }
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

    if ipc::is_instance_running() {
        let _ = ipc::send_command("show_mini", None);
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(8)
        .enable_all()
        .build()
        .expect("failed to build Tokio runtime");
    hoverdict_core::runtime::init(rt.handle().clone());

    init_slint_backend().expect("failed to initialize Slint backend");
    #[cfg(target_os = "macos")]
    hoverdict_core::platform::set_accessory_activation_policy();

    let cfg = AppConfig::load();
    hoverdict_core::core::log::set_enabled(cfg.enable_debug_log);
    let auto_update_enabled = cfg.auto_update;
    let start_hidden = start_hidden || cfg.start_hidden;
    let exe_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "hoverdict".into());

    #[cfg(target_os = "macos")]
    if cfg.auto_start && exe_path.ends_with(".app/Contents/MacOS/hoverdict")
        && !exe_path.starts_with("/Volumes/") && !exe_path.contains("/AppTranslocation/")
    {
        if let Err(e) = hoverdict_core::platform::sync_autostart(true, &exe_path, cfg.start_hidden) {
            hoverdict_core::core::log::warn("autostart", &e);
        }
    }

    let listener_cfg = Arc::new(Mutex::new(ListenerConfig {
        hotkeys: cfg.effective_hotkeys(),
        enable_mouse_selection: cfg.selection_popup_enabled()
            || (!cfg!(target_os = "macos")
                && (cfg.selection_hotkey_enabled() || cfg.gesture_uses_selection())),
        enable_hover_lookup: cfg.enable_hover_lookup,
        hover_modifier: cfg.hover_lookup_modifier.clone(),
        selection_hold_ms: cfg.selection_hold_ms,
        hover_hold_ms: cfg.hover_hold_ms,
        hover_delay_ms: cfg.hover_lookup_delay_ms,
        enable_mouse_gestures: cfg.mouse_gestures.enabled,
        gesture_button: cfg.mouse_gestures.button.clone(),
        gesture_min_distance_px: cfg.mouse_gestures.min_distance_px,
        gesture_actions: cfg.mouse_gestures.actions.clone(),
    }));

    let initial_sc_token =
        hoverdict_core::core::config::load_screencast_token(&cfg.screencast_restore_token);
    let engine = Arc::new(ServiceEngine::new(&cfg.proxy_mode, &cfg.proxy_url));
    let state = Arc::new(AppState::new(
        cfg,
        engine,
        Arc::new(SilentCapturer::new(initial_sc_token)),
        Arc::clone(&listener_cfg),
        updated_open_ver.clone(),
        exe_path,
    ));

    let slint_host = SlintHost::new();
    let ctx = AppContext::new(state, slint_host.clone());
    slint_host.bind_context(Arc::clone(&ctx));

    #[cfg(target_os = "linux")]
    let _tray_guard = tray::setup_tray(Arc::clone(&ctx), rt.handle())
        .map_err(|e| hoverdict_core::core::log::warn("tray", &format!("tray init failed: {e}")))
        .ok();
    #[cfg(not(target_os = "linux"))]
    let _tray_guard = tray::setup_tray(Arc::clone(&ctx))
        .map_err(|e| hoverdict_core::core::log::warn("tray", &format!("tray init failed: {e}")))
        .ok();

    let ctx_ipc = Arc::clone(&ctx);
    if !ipc::start_server(move |action, payload| {
        handle_action(&ctx_ipc, &action, payload);
    }) {
        hoverdict_core::core::log::warn(
            "ipc",
            "another HoverDict instance already owns the IPC endpoint; exiting duplicate instance",
        );
        if !start_hidden {
            let _ = ipc::send_command("show_mini", None);
        }
        return;
    }
    // Only the endpoint owner may recover interrupted model installations.
    hoverdict_core::platform::ocr::ppocr::cleanup_pending_deletes();

    spawn_input_listener(Arc::clone(&ctx), listener_cfg);
    spawn_background_prewarm(Arc::clone(&ctx));
    spawn_periodic_janitor(Arc::clone(&ctx));

    let should_show_mini = !start_hidden && updated_open_ver.is_none();
    handle_post_update_launch(&ctx, updated_open_ver, updated_silent_ver, auto_update_enabled);
    if should_show_mini {
        ctx.ui.show_managed_window(WindowId::Mini);
    }

    if let Err(e) = run_event_loop_until_quit() {
        hoverdict_core::core::log::error("slint", &format!("event loop error: {e}"));
    }
    ctx.cleanup_on_exit();
    ipc::cleanup_runtime();
}
