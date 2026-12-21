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
pub fn init_slint_backend() -> Result<(), slint::PlatformError> {
    #[cfg(target_os = "windows")]
    {
        slint::BackendSelector::new().select()
    }
    #[cfg(not(target_os = "windows"))]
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
