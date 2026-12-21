use image::RgbImage;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

/// Check macOS Screen Recording permission; on first denial per session, trigger the
/// native macOS permission prompt and notify the user where to grant it.
pub fn ensure_screen_capture_permission() -> bool {
    if unsafe { CGPreflightScreenCaptureAccess() } {
        return true;
    }
    static PROMPTED: AtomicBool = AtomicBool::new(false);
    if !PROMPTED.swap(true, Ordering::SeqCst) {
        let granted = unsafe { CGRequestScreenCaptureAccess() };
        if granted {
            return true;
        }
        crate::platform::send_notification(
            "HoverDict 需要屏幕录制权限",
            "请在「系统设置 → 隐私与安全性 → 屏幕录制」中允许 HoverDict，授权后重启生效",
        );
    }
    false
}

pub struct SilentCapturer;

impl SilentCapturer {
    pub fn new(_restore_token: String) -> Self {
        Self
    }
    pub fn needs_wayland_auth(&self) -> bool {
        false
    }
    pub fn needs_monitor_reauth(&self) -> bool {
        false
    }
    pub fn restore_token(&self) -> String {
        String::new()
    }
    pub fn clear_restore_token(&self) {}
    pub async fn start_portal_session(&self) -> Result<String, String> {
        Ok(String::new())
    }
    pub async fn capture_region(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        sw: i32,
        sh: i32,
    ) -> Option<(RgbImage, i32, i32, f32, f32)> {
        if !ensure_screen_capture_permission() {
            return None;
        }
        // When the cursor is on the main display (0..sw, 0..sh), clamp the capture rect
        // to display bounds so `screencapture -R` never clips silently and skews `sx`/`sy`.
        let cx = x + w / 2;
        let cy = y + h / 2;
        let mut ax = x;
        let mut ay = y;
        let mut x2 = x + w.max(1);
        let mut y2 = y + h.max(1);
        if cx >= 0 && ax < 0 {
            ax = 0;
        }
        if cy >= 0 && ay < 0 {
            ay = 0;
        }
        if sw > 0 && cx < sw && x2 > sw {
            x2 = sw;
        }
        if sh > 0 && cy < sh && y2 > sh {
            y2 = sh;
        }
        let aw = (x2 - ax).max(1);
        let ah = (y2 - ay).max(1);

        tokio::task::spawn_blocking(move || {
            struct TempCleanup(std::path::PathBuf);
            impl Drop for TempCleanup {
                fn drop(&mut self) {
                    let _ = std::fs::remove_file(&self.0);
                }
            }
            let tmp = std::env::temp_dir()
                .join(format!("hd_hov_{}.png", uuid::Uuid::new_v4().simple()));
            let _cleanup = TempCleanup(tmp.clone());
            let rect = format!("{ax},{ay},{aw},{ah}");
            let ok = Command::new("screencapture")
                .args(["-x", "-R", &rect])
                .arg(&tmp)
                .status()
                .ok()?
                .success();
            if !ok || !tmp.exists() {
                return None;
            }
            let img = image::open(&tmp).ok()?.to_rgb8();
            let sx = img.width() as f32 / aw as f32;
            let sy = img.height() as f32 / ah as f32;
            Some((img, ax, ay, sx, sy))
        })
        .await
        .ok()
        .flatten()
    }
    pub async fn release_if_restorable(&self) {}
    pub fn purge_stale_frame(&self) {}
    pub fn stop(&self) {}
}
