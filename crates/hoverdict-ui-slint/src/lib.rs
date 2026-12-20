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

/// Configure Slint's winit backend for lowest memory & transparent borderless popups.
pub fn init_slint_backend() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attrs| {
            // Enable per-pixel alpha transparency for frameless popup/hover/overlay windows
            // (decorated mini & settings windows keep their opaque Theme.bg background).
            attrs.with_transparent(true)
        })
        .select()
}

/// Run the Slint event loop until `UiHost::quit()` is invoked (stays alive in tray when all windows are hidden).
pub fn run_event_loop_until_quit() -> Result<(), slint::PlatformError> {
    slint::run_event_loop_until_quit()
}
