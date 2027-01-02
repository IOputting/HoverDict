//! Cross-platform system tray: `tray-icon` on Windows/macOS, pure-Rust `ksni` (D-Bus SNI) on Linux.

use std::sync::Arc;

use hoverdict_core::flows::handle_action;
use hoverdict_core::ui_host::AppContext;

#[cfg(not(target_os = "linux"))]
pub struct TrayGuard {
    _tray: tray_icon::TrayIcon,
}

fn decode_tray_rgba_32() -> Result<(Vec<u8>, u32, u32), Box<dyn std::error::Error>> {
    hoverdict_ui_slint::app_icon_rgba_32().ok_or_else(|| "failed to decode tray icon".into())
}

#[cfg(not(target_os = "linux"))]
pub fn setup_tray(ctx: Arc<AppContext>) -> Result<TrayGuard, Box<dyn std::error::Error>> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let (rgba, w, h) = decode_tray_rgba_32()?;
    let icon = Icon::from_rgba(rgba, w, h)?;

    let m_mini = MenuItem::with_id("show_mini", "显示翻译窗口", true, None);
    let m_sel = MenuItem::with_id("translate_selection", "翻译选中文字", true, None);
    let m_ocr = MenuItem::with_id("ocr_translate", "OCR 截图翻译", true, None);
    let m_shot = MenuItem::with_id("screenshot_copy", "截图仅复制", true, None);
    let m_set = MenuItem::with_id("settings", "设置", true, None);
    let m_quit = MenuItem::with_id("quit", "退出 HoverDict", true, None);
    let sep1 = PredefinedMenuItem::separator();
    let sep2 = PredefinedMenuItem::separator();

    let menu = Menu::new();
    menu.append_items(&[&m_mini, &sep1, &m_sel, &m_ocr, &m_shot, &sep2, &m_set, &m_quit])?;

    let ctx_menu = Arc::clone(&ctx);
    MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
        if ev.id.0.as_str() == "translate_selection" {
            #[cfg(target_os = "windows")]
            {
                // Restore the external target window synchronously inside WM_COMMAND while
                // HoverDict's tray menu window still owns Windows' foreground lock.
                let target = ctx_menu
                    .state
                    .selection
                    .peek_tray_target(std::time::Duration::from_secs(30))
                    .or_else(|| {
                        hoverdict_core::platform::selection::last_external_foreground(
                            std::time::Duration::from_secs(120),
                        )
                    });
                if let Some((win, pid)) = target {
                    hoverdict_core::platform::selection::restore_external_foreground(win, pid);
                }
            }
            hoverdict_core::flows::handle_tray_translate_selection(&ctx_menu);
        } else {
            ctx_menu.state.selection.clear_tray_snapshot();
            handle_action(&ctx_menu, ev.id.0.as_str(), None);
        }
    }));

    let ctx_icon = Arc::clone(&ctx);
    #[cfg(target_os = "windows")]
    let mini_was_visible_on_down = std::sync::atomic::AtomicBool::new(false);
    TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| match ev {
        TrayIconEvent::Click {
            button,
            button_state: MouseButtonState::Down,
            ..
        } => {
            // Capture the external foreground target synchronously before the OS tray menu
            // steals focus (Windows SetForegroundWindow + TrackPopupMenu / macOS performClick).
            let target = hoverdict_core::platform::selection::external_foreground_id();
            ctx_icon
                .state
                .selection
                .begin_tray_interaction(target, std::time::Duration::from_secs(30));
            #[cfg(target_os = "windows")]
            if button == MouseButton::Left {
                mini_was_visible_on_down.store(
                    ctx_icon.ui.is_window_visible(hoverdict_core::ui_host::WindowId::Mini),
                    std::sync::atomic::Ordering::SeqCst,
                );
            }
            #[cfg(not(target_os = "windows"))]
            let _ = button;
        }
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } => {
            // On macOS, left-click opens the attached status-bar menu natively; do not also
            // toggle MiniWindow on the same click.
            #[cfg(target_os = "windows")]
            {
                if mini_was_visible_on_down.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    ctx_icon.ui.hide_mini();
                } else {
                    ctx_icon
                        .ui
                        .show_managed_window(hoverdict_core::ui_host::WindowId::Mini);
                }
            }
        }
        _ => {}
    }));

    let tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .with_tooltip("HoverDict")
        .build()?;

    Ok(TrayGuard { _tray: tray })
}

#[cfg(target_os = "linux")]
pub struct TrayGuard {
    _handle: ksni::Handle<LinuxTray>,
}

#[cfg(target_os = "linux")]
struct LinuxTray {
    ctx: Arc<AppContext>,
    icon_pixmap: Vec<ksni::Icon>,
    needs_input_perm: bool,
}

#[cfg(target_os = "linux")]
impl ksni::Tray for LinuxTray {
    fn id(&self) -> String {
        "io.github.hoverdict".into()
    }

    fn title(&self) -> String {
        "HoverDict".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon_pixmap.clone()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.ctx.ui.toggle_mini();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        use ksni::MenuItem;

        let mut items: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: "显示翻译窗口".into(),
                activate: Box::new(|this: &mut Self| {
                    handle_action(&this.ctx, "show_mini", None);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "翻译选中文字".into(),
                activate: Box::new(|this: &mut Self| {
                    hoverdict_core::flows::handle_tray_translate_selection(&this.ctx);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "OCR 截图翻译".into(),
                activate: Box::new(|this: &mut Self| {
                    handle_action(&this.ctx, "ocr_translate", None);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "截图仅复制".into(),
                activate: Box::new(|this: &mut Self| {
                    handle_action(&this.ctx, "screenshot_copy", None);
                }),
                ..Default::default()
            }
            .into(),
        ];

        if self.needs_input_perm {
            items.push(
                StandardItem {
                    label: "授权悬停取词权限 (input 组)".into(),
                    activate: Box::new(|this: &mut Self| {
                        handle_action(&this.ctx, "grant_input_perm", None);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "设置".into(),
                activate: Box::new(|this: &mut Self| {
                    handle_action(&this.ctx, "settings", None);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: "退出 HoverDict".into(),
                activate: Box::new(|this: &mut Self| {
                    handle_action(&this.ctx, "quit", None);
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

#[cfg(target_os = "linux")]
pub fn setup_tray(
    ctx: Arc<AppContext>,
    rt: &tokio::runtime::Handle,
) -> Result<TrayGuard, Box<dyn std::error::Error>> {
    use ksni::TrayMethods;

    let (rgba, w, h) = decode_tray_rgba_32()?;
    // StatusNotifierItem expects network byte order ARGB32 (32x32 = 4 KB instead of 1 MB)
    let mut argb = Vec::with_capacity((w * h * 4) as usize);
    for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
        argb.push(a);
        argb.push(r);
        argb.push(g);
        argb.push(b);
    }
    let tray = LinuxTray {
        ctx,
        icon_pixmap: vec![ksni::Icon {
            width: w as i32,
            height: h as i32,
            data: argb,
        }],
        needs_input_perm: !hoverdict_core::platform::hotkeys::has_evdev_access(),
    };
    let handle = rt.block_on(async { tray.spawn().await })?;
    Ok(TrayGuard { _handle: handle })
}
