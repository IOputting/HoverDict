use image::RgbImage;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

pub fn capture_granted() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Check macOS Screen Recording permission; on first denial per session, trigger the
/// native macOS permission prompt and notify the user where to grant it.
pub fn ensure_screen_capture_permission() -> bool {
    check_capture_permission(true)
}

fn check_capture_permission(explicit: bool) -> bool {
    if unsafe { CGPreflightScreenCaptureAccess() } {
        return true;
    }
    static PROMPTED: AtomicBool = AtomicBool::new(false);
    let first = !PROMPTED.swap(true, Ordering::SeqCst);
    if first {
        let granted = unsafe { CGRequestScreenCaptureAccess() };
        if granted {
            return true;
        }
    }
    if first || explicit {
        crate::platform::send_notification(
            "HoverDict 需要屏幕录制权限",
            "请在「系统设置 → 隐私与安全性 → 屏幕录制」中允许 HoverDict，授权后重启生效",
        );
    }
    false
}

// Always reap a timed-out child so a hung system tool cannot hold the capture lock.
pub(crate) fn run_capture(cmd: &mut Command, timeout_secs: u64) -> Result<bool, String> {
    let mut child = cmd.spawn().map_err(|e| format!("无法启动系统截图工具：{e}"))?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if start.elapsed().as_secs() < timeout_secs => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result.err().map_or_else(|| "系统截图超时，请重试".into(), |e| e.to_string()));
            }
        }
    }
}

#[test]
fn capture_command_deadline() {
    assert!(run_capture(Command::new("/bin/sleep").arg("5"), 0)
        .unwrap_err().contains("超时"));
    assert!(run_capture(Command::new("/bin/sleep").arg("0"), 2).unwrap());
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
        self.capture_region_anchored(x, y, w, h, x + w / 2, y + h / 2, sw, sh)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn capture_region_anchored(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        anchor_x: i32,
        anchor_y: i32,
        _sw: i32,
        _sh: i32,
    ) -> Option<(RgbImage, i32, i32, f32, f32)> {
        if !check_capture_permission(false) {
            return None;
        }
        // Global CoreGraphics points, including negative display origins.
        let [left, top, width, height] = crate::platform::apple::display(anchor_x, anchor_y)?;
        let ax = x.max(left);
        let ay = y.max(top);
        let x2 = (x + w).min(left + width);
        let y2 = (y + h).min(top + height);
        if ax >= x2 || ay >= y2 {
            return None;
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
            let tmp = crate::core::cache::create_owned_temp_path("hd_hov", "png").ok()?;
            let _cleanup = TempCleanup(tmp.clone());
            let rect = format!("{ax},{ay},{aw},{ah}");
            let ok = run_capture(
                Command::new("/usr/sbin/screencapture")
                    .args(["-x", "-t", "png"]).arg(format!("-R{rect}")).arg(&tmp),
                4,
            ).inspect_err(|e| crate::core::log::warn("hover", e)).ok()?;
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
