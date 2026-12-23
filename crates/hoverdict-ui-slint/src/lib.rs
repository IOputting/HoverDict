slint::include_modules!();

pub mod host;
mod hover;
mod icons;
mod mini;
mod overlay;
mod pop;
mod settings;
#[cfg(target_os = "linux")]
mod snip;
mod win_native;

pub use host::SlintHost;
pub use win_native::trim_process_working_set;

/// Configure Slint's winit software backend for lowest memory & smallest binary.
/// On Linux, explicitly prefer X11/XWayland when `DISPLAY` is available (unless
/// `HOVERDICT_FORCE_WAYLAND=1` is set) because winit 0.30 removed `WINIT_UNIX_BACKEND`
/// and native Wayland cannot globally position popup/overlay windows.
/// `WAYLAND_DISPLAY` is preserved untouched for PipeWire ScreenCast and `wl-paste`.
pub fn init_slint_backend() -> Result<(), slint::PlatformError> {
    #[cfg(target_os = "windows")]
    {
        slint::BackendSelector::new().select()
    }
    #[cfg(target_os = "linux")]
    {
        let force_wayland = std::env::var_os("HOVERDICT_FORCE_WAYLAND")
            .map(|v| !v.is_empty() && v != "0")
            .unwrap_or(false);
        if !force_wayland && std::env::var_os("DISPLAY").is_some() {
            use slint::winit_030::winit::platform::x11::EventLoopBuilderExtX11;
            let mut builder = slint::winit_030::winit::event_loop::EventLoop::with_user_event();
            builder.with_x11();
            if slint::BackendSelector::new()
                .with_winit_event_loop_builder(builder)
                .with_winit_window_attributes_hook(|attrs| attrs.with_transparent(true))
                .select()
                .is_ok()
            {
                return Ok(());
            }
        }
        slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|attrs| attrs.with_transparent(true))
            .select()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|attrs| attrs.with_transparent(true))
            .select()
    }
}

/// Run the Slint event loop until `UiHost::quit()` is invoked (stays alive in tray when all windows are hidden).
pub fn run_event_loop_until_quit() -> Result<(), slint::PlatformError> {
    slint::run_event_loop_until_quit()
}
