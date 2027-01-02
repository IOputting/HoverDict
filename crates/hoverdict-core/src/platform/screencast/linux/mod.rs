//! Linux silent screen region capturer (Wayland PipeWire Portal / grim / X11 scrot).

mod portal;
mod stream;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use image::RgbImage;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CLI_CAPTURE_TIMEOUT: Duration = Duration::from_secs(4);

fn run_cmd_stdout_with_timeout(mut cmd: Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let data = reader.join().ok()?;
                return status.success().then_some(data);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

use crate::core::cache::PIPEWIRE_IDLE_TIMEOUT;
use crate::core::sync::LockExt;
use crate::platform::{desktop_env, is_wayland, which};

use portal::close_portal_session;

struct PwStream {
    pipeline: gst::Pipeline,
    appsink: gst_app::AppSink,
    // Declared after the pipeline and sink so these are dropped first.
    _remote: std::os::fd::OwnedFd,
    mon_x: i32,
    mon_y: i32,
    mon_w: i32,
    mon_h: i32,
    last_frame: Option<(Arc<RgbImage>, Instant)>,
}

struct PwState {
    dbus_conn: Option<zbus::Connection>,
    session_path: Option<String>,
    streams: Vec<PwStream>,
    last_used: Instant,
    restore_token: String,
    missing_monitor_auth: bool,
}

pub struct SilentCapturer {
    state: Arc<Mutex<PwState>>,
    session_lock: Arc<tokio::sync::Mutex<()>>,
}

impl SilentCapturer {
    pub fn new(restore_token: String) -> Self {
        let _ = gst::init();
        Self {
            state: Arc::new(Mutex::new(PwState {
                dbus_conn: None,
                session_path: None,
                streams: Vec::new(),
                last_used: Instant::now(),
                restore_token,
                missing_monitor_auth: false,
            })),
            session_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn needs_wayland_auth(&self) -> bool {
        if !is_wayland() || matches!(desktop_env().as_str(), "sway" | "hyprland") {
            return false;
        }
        let guard = self.state.lock_safe();
        guard.streams.is_empty() && guard.restore_token.is_empty()
    }

    pub fn needs_monitor_reauth(&self) -> bool {
        if !is_wayland() || matches!(desktop_env().as_str(), "sway" | "hyprland") {
            return false;
        }
        self.state.lock_safe().missing_monitor_auth
    }

    pub fn restore_token(&self) -> String {
        self.state.lock_safe().restore_token.clone()
    }

    pub fn clear_restore_token(&self) {
        let mut g = self.state.lock_safe();
        g.restore_token.clear();
        g.missing_monitor_auth = false;
        crate::core::config::save_screencast_token("");
    }


    pub async fn capture_region(
        &self,
        rx: i32,
        ry: i32,
        rw: i32,
        rh: i32,
        screen_w: i32,
        screen_h: i32,
    ) -> Option<(RgbImage, i32, i32, f32, f32)> {
        let rw = rw.max(16);
        let rh = rh.max(12);
        self.capture_region_anchored(rx, ry, rw, rh, rx + rw / 2, ry + rh / 2, screen_w, screen_h)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn capture_region_anchored(
        &self,
        rx: i32,
        ry: i32,
        rw: i32,
        rh: i32,
        anchor_x: i32,
        anchor_y: i32,
        screen_w: i32,
        screen_h: i32,
    ) -> Option<(RgbImage, i32, i32, f32, f32)> {
        let rw = rw.max(16);
        let rh = rh.max(12);

        // 1. wlroots (Sway / Hyprland) — grim natively supports negative multi-monitor coordinates
        if is_wayland() && matches!(desktop_env().as_str(), "sway" | "hyprland") && which("grim") {
            let geom = format!("{rx},{ry} {rw}x{rh}");
            let res = tokio::task::spawn_blocking(move || {
                let mut cmd = Command::new("grim");
                cmd.args(["-g", &geom, "-"]);
                let stdout = run_cmd_stdout_with_timeout(cmd, CLI_CAPTURE_TIMEOUT)?;
                let img = image::load_from_memory(&stdout).ok()?;
                let rgb = img.to_rgb8();
                let sx = rgb.width() as f32 / rw as f32;
                let sy = rgb.height() as f32 / rh as f32;
                Some((rgb, rx, ry, sx, sy))
            })
            .await
            .ok()
            .flatten();
            if res.is_some() {
                return res;
            }
        }

        // 2. GNOME / KDE Wayland via on-demand PipeWire ScreenCast (multi-monitor aware).
        // Select monitor stream using the true cursor anchor `(anchor_x, anchor_y)` instead of
        // the asymmetric crop center so hovering near the bottom edge never picks the wrong monitor.
        if is_wayland() {
            self.ensure_session_started().await?;
            let (frame, mx, my, mw, mh) = self
                .grab_stream_for_point(anchor_x, anchor_y, screen_w, screen_h)
                .await?;
            let fw = frame.width() as i32;
            let fh = frame.height() as i32;
            let sx = if mw > 0 { fw as f32 / mw as f32 } else { 1.0 };
            let sy = if mh > 0 { fh as f32 / mh as f32 } else { 1.0 };
            let rel_rx = rx - mx;
            let rel_ry = ry - my;
            let x1 = ((rel_rx as f32 * sx).round() as i32).clamp(0, fw - 1);
            let y1 = ((rel_ry as f32 * sy).round() as i32).clamp(0, fh - 1);
            let x2 = (((rel_rx + rw) as f32 * sx).round() as i32).clamp(x1 + 1, fw);
            let y2 = (((rel_ry + rh) as f32 * sy).round() as i32).clamp(y1 + 1, fh);
            let crop = image::imageops::crop_imm(
                &*frame,
                x1 as u32,
                y1 as u32,
                (x2 - x1) as u32,
                (y2 - y1) as u32,
            )
            .to_image();
            let actual_lx = mx + (x1 as f32 / sx).round() as i32;
            let actual_ly = my + (y1 as f32 / sy).round() as i32;
            return Some((crop, actual_lx, actual_ly, sx, sy));
        }

        // 3. X11 fallback via import (ImageMagick) or scrot
        let crx = rx.max(0);
        let cry = ry.max(0);
        if which("import") {
            let crop_arg = format!("{rw}x{rh}+{crx}+{cry}");
            let res = tokio::task::spawn_blocking(move || {
                let mut cmd = Command::new("import");
                cmd.args(["-window", "root", "-crop", &crop_arg, "png:-"]);
                let stdout = run_cmd_stdout_with_timeout(cmd, CLI_CAPTURE_TIMEOUT)?;
                let img = image::load_from_memory(&stdout).ok()?;
                Some((img.to_rgb8(), crx, cry, 1.0, 1.0))
            })
            .await
            .ok()
            .flatten();
            if res.is_some() {
                return res;
            }
        }
        None
    }

    async fn ensure_session_started(&self) -> Option<()> {
        let _guard = self.session_lock.lock().await;
        let needs_start = {
            let g = self.state.lock_safe();
            g.streams.is_empty() && !g.restore_token.is_empty()
        };
        if needs_start {
            let mut last_err = String::new();
            for attempt in 0..2 {
                match self.start_portal_session().await {
                    Ok(_) => return Some(()),
                    Err(e) => {
                        last_err = e;
                        if last_err.contains("Portal rejected") {
                            break;
                        }
                        if attempt == 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(220)).await;
                        }
                    }
                }
            }
            crate::core::log::warn(
                "screencast",
                &format!("PipeWire auto-restore failed: {last_err}"),
            );
            // Only clear restore_token if the portal explicitly rejected it;
            // transient D-Bus/PipeWire hiccups must NOT permanently break Wayland OCR overlay!
            if last_err.contains("Portal rejected") {
                self.clear_restore_token();
            }
            return None;
        }
        Some(())
    }

    fn schedule_idle_stop(&self) {
        self.schedule_idle_stop_after(PIPEWIRE_IDLE_TIMEOUT);
    }

    fn schedule_idle_stop_after(&self, delay: std::time::Duration) {
        let state_idle = self.state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let taken = {
                let mut g = state_idle.lock_safe();
                if !g.streams.is_empty() && g.last_used.elapsed() >= delay {
                    let streams: Vec<PwStream> = std::mem::take(&mut g.streams);
                    let conn = g.dbus_conn.take();
                    let sp = g.session_path.take();
                    Some((streams, conn, sp))
                } else {
                    None
                }
            };
            if let Some((streams, conn, sp)) = taken {
                let _ = tokio::task::spawn_blocking(move || {
                    for s in streams {
                        let _ = s.pipeline.set_state(gst::State::Null);
                    }
                })
                .await;
                close_portal_session(conn, sp).await;
            }
        });
    }

    /// Immediately tear down the active PipeWire ScreenCast session once we have
    /// captured the frame(s) and have a persisted `restore_token` for silent
    /// re-entry next time, so GNOME/KDE never keeps the screen-sharing indicator
    /// active after OCR/screenshot is already done.
    pub async fn release_if_restorable(&self) {
        let _guard = self.session_lock.lock().await;
        let taken = {
            let mut g = self.state.lock_safe();
            if g.streams.is_empty() || g.restore_token.is_empty() {
                None
            } else {
                let streams: Vec<PwStream> = std::mem::take(&mut g.streams);
                let conn = g.dbus_conn.take();
                let sp = g.session_path.take();
                Some((streams, conn, sp))
            }
        };
        if let Some((streams, conn, sp)) = taken {
            let _ = tokio::task::spawn_blocking(move || {
                for s in streams {
                    let _ = s.pipeline.set_state(gst::State::Null);
                }
            })
            .await;
            close_portal_session(conn, sp).await;
            crate::core::log::info("screencast", "released PipeWire session after capture");
        }
    }

    pub fn purge_stale_frame(&self) {
        let stale_streams = {
            let mut g = self.state.lock_safe();
            if !g.streams.is_empty() && g.last_used.elapsed() >= PIPEWIRE_IDLE_TIMEOUT {
                g.dbus_conn = None;
                g.session_path = None;
                std::mem::take(&mut g.streams)
            } else {
                Vec::new()
            }
        };
        for s in stale_streams {
            let _ = s.pipeline.set_state(gst::State::Null);
        }
    }

    pub fn stop(&self) {
        let streams = {
            let mut g = self.state.lock_safe();
            g.dbus_conn = None;
            g.session_path = None;
            std::mem::take(&mut g.streams)
        };
        for s in streams {
            let _ = s.pipeline.set_state(gst::State::Null);
        }
    }
}
