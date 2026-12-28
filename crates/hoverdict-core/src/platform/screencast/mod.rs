//! Cross-platform silent screen region capturer for Hover OCR
//! (Linux PipeWire/grim/scrot, Windows GDI BitBlt, macOS screencapture).

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::SilentCapturer;
#[cfg(target_os = "macos")]
pub(crate) use macos::run_capture;
#[cfg(target_os = "macos")]
pub use macos::{capture_granted, ensure_screen_capture_permission, SilentCapturer};
#[cfg(target_os = "windows")]
pub use windows::SilentCapturer;
