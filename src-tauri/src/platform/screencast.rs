//! Cross-platform silent screen region capturer for Hover OCR
//! (Linux PipeWire/grim/scrot, Windows GDI BitBlt, macOS screencapture).

#[cfg(target_os = "linux")]
mod imp {
    use futures_util::StreamExt;
    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;
    use gstreamer_video as gst_video;
    use image::RgbImage;
    use std::collections::HashMap;
    use std::os::unix::io::AsRawFd;
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};

    use crate::core::cache::PIPEWIRE_FRAME_TTL;
    use crate::core::sync::LockExt;
    use crate::platform::{desktop_env, is_wayland, which};

struct PwState {
    _dbus_conn: Option<zbus::Connection>,
    pipeline: Option<gst::Pipeline>,
    appsink: Option<gst_app::AppSink>,
    last_frame: Option<(RgbImage, Instant)>,
    last_used: Instant,
    is_playing: bool,
    restore_token: String,
}

pub struct SilentCapturer {
    state: Arc<Mutex<PwState>>,
}

impl SilentCapturer {
    pub fn new(restore_token: String) -> Self {
        let _ = gst::init();
        Self {
            state: Arc::new(Mutex::new(PwState {
                _dbus_conn: None,
                pipeline: None,
                appsink: None,
                last_frame: None,
                last_used: Instant::now(),
                is_playing: false,
                restore_token,
            })),
        }
    }

    pub fn needs_wayland_auth(&self) -> bool {
        if !is_wayland() || matches!(desktop_env().as_str(), "sway" | "hyprland") {
            return false;
        }
        let guard = self.state.lock_safe();
        guard.appsink.is_none() && guard.restore_token.is_empty()
    }

    pub fn restore_token(&self) -> String {
        self.state.lock_safe().restore_token.clone()
    }

    pub fn clear_restore_token(&self) {
        self.state.lock_safe().restore_token.clear();
    }

    pub async fn start_portal_session(&self) -> Result<String, String> {
        let token_in = self.restore_token();
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        let sender = conn
            .unique_name()
            .ok_or("no dbus unique name")?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");

        let proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
        )
        .await
        .map_err(|e| e.to_string())?;

        // Helper: subscribe to Request::Response before calling method
        async fn call_portal<'a>(
            conn: &zbus::Connection,
            sender: &str,
            handle_token: &str,
            call: impl std::future::Future<Output = zbus::Result<OwnedObjectPath>>,
        ) -> Result<HashMap<String, OwnedValue>, String> {
            let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{handle_token}");
            let req_proxy = zbus::Proxy::new(
                conn,
                "org.freedesktop.portal.Desktop",
                req_path.as_str(),
                "org.freedesktop.portal.Request",
            )
            .await
            .map_err(|e| e.to_string())?;
            let mut stream = req_proxy
                .receive_signal("Response")
                .await
                .map_err(|e| e.to_string())?;

            call.await.map_err(|e| e.to_string())?;

            let msg = tokio::time::timeout(std::time::Duration::from_secs(30), stream.next())
                .await
                .map_err(|_| "Portal timeout".to_string())?
                .ok_or("Portal signal closed")?;
            let (code, results): (u32, HashMap<String, OwnedValue>) =
                msg.body().deserialize().map_err(|e| e.to_string())?;
            if code != 0 {
                return Err(format!("Portal rejected (code={code})"));
            }
            Ok(results)
        }

        // 1. CreateSession
        let t1 = format!("ed_cs_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let s_tok = format!("ed_s_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let mut opts1: HashMap<&str, Value<'_>> = HashMap::new();
        opts1.insert("handle_token", Value::from(t1.as_str()));
        opts1.insert("session_handle_token", Value::from(s_tok.as_str()));
        let r1 = call_portal(&conn, &sender, &t1, proxy.call("CreateSession", &(opts1,))).await?;
        let sess_str: String = r1
            .get("session_handle")
            .and_then(|v| v.downcast_ref::<zbus::zvariant::Str>().ok())
            .map(|s| s.to_string())
            .ok_or("missing session_handle")?;
        let sess_path = zbus::zvariant::ObjectPath::try_from(sess_str.as_str()).map_err(|e| e.to_string())?;

        // 2. SelectSources (monitor, cursor hidden, persist_mode=2)
        let t2 = format!("ed_ss_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let mut opts2: HashMap<&str, Value<'_>> = HashMap::new();
        opts2.insert("handle_token", Value::from(t2.as_str()));
        opts2.insert("types", Value::from(1u32));
        opts2.insert("multiple", Value::from(false));
        opts2.insert("cursor_mode", Value::from(1u32));
        opts2.insert("persist_mode", Value::from(2u32));
        if !token_in.is_empty() {
            opts2.insert("restore_token", Value::from(token_in.as_str()));
        }
        call_portal(
            &conn,
            &sender,
            &t2,
            proxy.call("SelectSources", &(&sess_path, opts2)),
        )
        .await?;

        // 3. Start
        let t3 = format!("ed_st_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let mut opts3: HashMap<&str, Value<'_>> = HashMap::new();
        opts3.insert("handle_token", Value::from(t3.as_str()));
        let r3 = call_portal(
            &conn,
            &sender,
            &t3,
            proxy.call("Start", &(&sess_path, "", opts3)),
        )
        .await?;

        let new_token = r3
            .get("restore_token")
            .and_then(|v| v.downcast_ref::<zbus::zvariant::Str>().ok())
            .map(|s| s.to_string())
            .unwrap_or_else(|| token_in.clone());

        // Extract first stream PipeWire node_id
        let streams_val = r3.get("streams").ok_or("no streams in Start response")?;
        let owned_streams = streams_val
            .try_clone()
            .map_err(|e| format!("streams clone: {e}"))?;
        let streams: Vec<(u32, HashMap<String, OwnedValue>)> = owned_streams
            .try_into()
            .map_err(|e| format!("streams decode: {e}"))?;
        let node_id = streams.first().ok_or("empty streams")?.0;

        // 4. OpenPipeWireRemote
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let pw_fd: OwnedFd = proxy
            .call("OpenPipeWireRemote", &(&sess_path, empty))
            .await
            .map_err(|e| e.to_string())?;
        // Dup fd so GStreamer owns its own copy cleanly
        let dup_fd = unsafe { libc::dup(pw_fd.as_raw_fd()) };
        if dup_fd < 0 {
            return Err("dup fd failed".into());
        }

        // 5. Build GStreamer pipeline
        let pipe_desc = format!(
            "pipewiresrc fd={dup_fd} path={node_id} do-timestamp=true keepalive-time=1000 ! \
             videoconvert ! video/x-raw,format=RGB ! \
             appsink name=sink max-buffers=1 drop=true sync=false"
        );
        let elem = gst::parse::launch(&pipe_desc).map_err(|e| e.to_string())?;
        let pipeline = elem
            .dynamic_cast::<gst::Pipeline>()
            .map_err(|_| "not a pipeline")?;
        let appsink = pipeline
            .by_name("sink")
            .ok_or("no appsink")?
            .dynamic_cast::<gst_app::AppSink>()
            .map_err(|_| "not appsink")?;
        pipeline
            .set_state(gst::State::Paused)
            .map_err(|e| format!("gst pause failed: {e}"))?;

        let mut guard = self.state.lock_safe();
        if let Some(old) = guard.pipeline.take() {
            let _ = old.set_state(gst::State::Null);
        }
        // CRITICAL: keep `conn` alive inside PwState! Dropping the D-Bus connection
        // causes xdg-desktop-portal to immediately terminate the ScreenCast session.
        guard._dbus_conn = Some(conn);
        guard.pipeline = Some(pipeline);
        guard.appsink = Some(appsink);
        guard.is_playing = false;
        guard.last_used = Instant::now();
        guard.restore_token = new_token.clone();
        Ok(new_token)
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
        let rx = rx.max(0);
        let ry = ry.max(0);
        let rw = rw.max(16);
        let rh = rh.max(12);

        // 1. wlroots (Sway / Hyprland)
        if is_wayland() && matches!(desktop_env().as_str(), "sway" | "hyprland") && which("grim") {
            if let Ok(out) = Command::new("grim")
                .args(["-g", &format!("{rx},{ry} {rw}x{rh}"), "-"])
                .output()
            {
                if out.status.success() {
                    if let Ok(img) = image::load_from_memory(&out.stdout) {
                        let rgb = img.to_rgb8();
                        let sx = rgb.width() as f32 / rw as f32;
                        let sy = rgb.height() as f32 / rh as f32;
                        return Some((rgb, rx, ry, sx, sy));
                    }
                }
            }
        }

        // 2. GNOME / KDE Wayland via PipeWire ScreenCast
        if is_wayland() {
            let needs_start = {
                let g = self.state.lock_safe();
                g.appsink.is_none() && !g.restore_token.is_empty()
            };
            if needs_start {
                match self.start_portal_session().await {
                    Ok(new_tok) => {
                        // Persist rotated restore_token immediately so future launches never re-prompt
                        if !new_tok.is_empty() {
                            let mut cfg = crate::core::config::AppConfig::load();
                            if cfg.screencast_restore_token != new_tok {
                                cfg.screencast_restore_token = new_tok;
                                let _ = cfg.save();
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("[HoverDict] PipeWire auto-restore failed: {e}");
                        self.clear_restore_token();
                        return None;
                    }
                }
            }
            let frame = self.grab_pipewire_frame_async().await?;
            let fw = frame.width() as i32;
            let fh = frame.height() as i32;
            let sx = if screen_w > 0 { fw as f32 / screen_w as f32 } else { 1.0 };
            let sy = if screen_h > 0 { fh as f32 / screen_h as f32 } else { 1.0 };
            let x1 = ((rx as f32 * sx).round() as i32).clamp(0, fw - 1);
            let y1 = ((ry as f32 * sy).round() as i32).clamp(0, fh - 1);
            let x2 = (((rx + rw) as f32 * sx).round() as i32).clamp(x1 + 1, fw);
            let y2 = (((ry + rh) as f32 * sy).round() as i32).clamp(y1 + 1, fh);
            let crop = image::imageops::crop_imm(&frame, x1 as u32, y1 as u32, (x2 - x1) as u32, (y2 - y1) as u32).to_image();
            let actual_lx = (x1 as f32 / sx).round() as i32;
            let actual_ly = (y1 as f32 / sy).round() as i32;
            return Some((crop, actual_lx, actual_ly, sx, sy));
        }

        // 3. X11 fallback via import (ImageMagick) or scrot
        if which("import") {
            if let Ok(out) = Command::new("import")
                .args(["-window", "root", "-crop", &format!("{rw}x{rh}+{rx}+{ry}"), "png:-"])
                .output()
            {
                if out.status.success() {
                    if let Ok(img) = image::load_from_memory(&out.stdout) {
                        return Some((img.to_rgb8(), rx, ry, 1.0, 1.0));
                    }
                }
            }
        }
        None
    }

    async fn grab_pipewire_frame_async(&self) -> Option<RgbImage> {
        let state = self.state.clone();
        let img = tokio::task::spawn_blocking(move || {
            let (pipeline, appsink, was_playing) = {
                let mut g = state.lock_safe();
                g.last_used = Instant::now();
                (g.pipeline.clone()?, g.appsink.clone()?, g.is_playing)
            };
            if !was_playing {
                if pipeline.set_state(gst::State::Playing).is_ok() {
                    state.lock_safe().is_playing = true;
                }
            }

            // Pull latest frame and drain any queued older sample
            let mut latest = appsink.try_pull_sample(gst::ClockTime::from_mseconds(450));
            while let Some(newer) = appsink.try_pull_sample(gst::ClockTime::from_mseconds(5)) {
                latest = Some(newer);
            }

            if let Some(sample) = latest {
                let caps = sample.caps()?;
                let info = gst_video::VideoInfo::from_caps(caps).ok()?;
                let buf = sample.buffer()?;
                let map = buf.map_readable().ok()?;
                let w = info.width();
                let h = info.height();
                let stride = info.stride()[0] as usize;
                let row_bytes = (w as usize) * 3;
                let data = map.as_slice();
                let mut rgb = Vec::with_capacity(row_bytes * h as usize);
                for y in 0..(h as usize) {
                    let start = y * stride;
                    if start + row_bytes <= data.len() {
                        rgb.extend_from_slice(&data[start..start + row_bytes]);
                    }
                }
                if let Some(img) = RgbImage::from_raw(w, h, rgb) {
                    let mut g = state.lock_safe();
                    g.last_frame = Some((img.clone(), Instant::now()));
                    g.last_used = Instant::now();
                    return Some(img);
                }
            }
            let mut g = state.lock_safe();
            if let Some((ref img, ts)) = g.last_frame {
                if ts.elapsed() < PIPEWIRE_FRAME_TTL {
                    return Some(img.clone());
                }
                g.last_frame = None;
            }
            None
        })
        .await
        .ok()
        .flatten();

        // Schedule automatic pause after idle period so PipeWire does not decode continuously
        let state_idle = self.state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(PIPEWIRE_FRAME_TTL).await;
            let _ = tokio::task::spawn_blocking(move || {
                let mut g = state_idle.lock_safe();
                if g.is_playing && g.last_used.elapsed() >= PIPEWIRE_FRAME_TTL {
                    if let Some(ref p) = g.pipeline {
                        let _ = p.set_state(gst::State::Paused);
                    }
                    g.is_playing = false;
                    g.last_frame = None;
                }
            })
            .await;
        });

        img
    }

    pub fn purge_stale_frame(&self) {
        let mut g = self.state.lock_safe();
        if let Some((_, ts)) = g.last_frame {
            if ts.elapsed() >= PIPEWIRE_FRAME_TTL {
                g.last_frame = None;
            }
        }
        if g.is_playing && g.last_used.elapsed() >= PIPEWIRE_FRAME_TTL {
            if let Some(ref p) = g.pipeline {
                let _ = p.set_state(gst::State::Paused);
            }
            g.is_playing = false;
        }
    }

    /// Grab a full-screen frame from the active PipeWire ScreenCast stream (GNOME/KDE Wayland)
    /// without invoking `org.freedesktop.portal.Screenshot` (avoids disrupting screen recording).
    pub async fn grab_full_frame(&self) -> Option<RgbImage> {
        if !is_wayland() || matches!(desktop_env().as_str(), "sway" | "hyprland") {
            return None;
        }
        let needs_start = {
            let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.appsink.is_none() && !g.restore_token.is_empty()
        };
        if needs_start {
            if let Ok(new_tok) = self.start_portal_session().await {
                if !new_tok.is_empty() {
                    let mut cfg = crate::core::config::AppConfig::load();
                    if cfg.screencast_restore_token != new_tok {
                        cfg.screencast_restore_token = new_tok;
                        let _ = cfg.save();
                    }
                }
            } else {
                return None;
            }
        }
        self.grab_pipewire_frame_async().await
    }

    pub fn stop(&self) {
        let mut g = self.state.lock_safe();
        if let Some(p) = g.pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
        g.appsink = None;
        g._dbus_conn = None;
    }
}
}

#[cfg(target_os = "windows")]
mod imp {
    use image::RgbImage;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        SRCCOPY,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    pub struct SilentCapturer;

    impl SilentCapturer {
        pub fn new(_restore_token: String) -> Self {
            Self
        }
        pub fn needs_wayland_auth(&self) -> bool {
            false
        }
        pub fn restore_token(&self) -> String {
            String::new()
        }
        pub async fn start_portal_session(&self) -> Result<String, String> {
            Ok(String::new())
        }
        pub async fn capture_region(
            &self,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            _sw: i32,
            _sh: i32,
        ) -> Option<(RgbImage, i32, i32, f32, f32)> {
            let (vx, vy, vw, vh) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
                )
            };
            let ax = x.clamp(vx, vx + vw - 1);
            let ay = y.clamp(vy, vy + vh - 1);
            let aw = w.min((vx + vw - ax).max(1)).max(1);
            let ah = h.min((vy + vh - ay).max(1)).max(1);

            tokio::task::spawn_blocking(move || unsafe {
                let hdc_screen = GetDC(std::ptr::null_mut());
                if hdc_screen.is_null() {
                    return None;
                }
                let hdc_mem = CreateCompatibleDC(hdc_screen);
                let hbm = CreateCompatibleBitmap(hdc_screen, aw, ah);
                if hdc_mem.is_null() || hbm.is_null() {
                    if !hbm.is_null() {
                        DeleteObject(hbm as _);
                    }
                    if !hdc_mem.is_null() {
                        DeleteDC(hdc_mem);
                    }
                    ReleaseDC(std::ptr::null_mut(), hdc_screen);
                    return None;
                }
                let old = SelectObject(hdc_mem, hbm as _);
                let ok = BitBlt(hdc_mem, 0, 0, aw, ah, hdc_screen, ax, ay, SRCCOPY);

                let mut bmi: BITMAPINFO = std::mem::zeroed();
                bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = aw;
                bmi.bmiHeader.biHeight = -ah; // top-down DIB
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB;

                let mut bgra = vec![0u8; (aw as usize) * (ah as usize) * 4];
                let got = if ok != 0 {
                    GetDIBits(
                        hdc_mem,
                        hbm,
                        0,
                        ah as u32,
                        bgra.as_mut_ptr() as *mut _,
                        &mut bmi,
                        DIB_RGB_COLORS,
                    )
                } else {
                    0
                };

                SelectObject(hdc_mem, old);
                DeleteObject(hbm as _);
                DeleteDC(hdc_mem);
                ReleaseDC(std::ptr::null_mut(), hdc_screen);

                if got == 0 {
                    return None;
                }
                let mut rgb = Vec::with_capacity((aw as usize) * (ah as usize) * 3);
                for px in bgra.chunks_exact(4) {
                    rgb.push(px[2]);
                    rgb.push(px[1]);
                    rgb.push(px[0]);
                }
                let img = RgbImage::from_raw(aw as u32, ah as u32, rgb)?;
                Some((img, ax, ay, 1.0, 1.0))
            })
            .await
            .ok()
            .flatten()
        }
        pub fn purge_stale_frame(&self) {}
        pub fn stop(&self) {}
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use image::RgbImage;
    use std::process::Command;

    pub struct SilentCapturer;

    impl SilentCapturer {
        pub fn new(_restore_token: String) -> Self {
            Self
        }
        pub fn needs_wayland_auth(&self) -> bool {
            false
        }
        pub fn restore_token(&self) -> String {
            String::new()
        }
        pub async fn start_portal_session(&self) -> Result<String, String> {
            Ok(String::new())
        }
        pub async fn capture_region(
            &self,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            _sw: i32,
            _sh: i32,
        ) -> Option<(RgbImage, i32, i32, f32, f32)> {
            let ax = x;
            let ay = y;
            let aw = w.max(1);
            let ah = h.max(1);

            tokio::task::spawn_blocking(move || {
                let tmp = std::env::temp_dir()
                    .join(format!("hd_hov_{}.png", uuid::Uuid::new_v4().simple()));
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
                let _ = std::fs::remove_file(&tmp);
                let sx = img.width() as f32 / aw as f32;
                let sy = img.height() as f32 / ah as f32;
                Some((img, ax, ay, sx, sy))
            })
            .await
            .ok()
            .flatten()
        }
        pub fn purge_stale_frame(&self) {}
        pub fn stop(&self) {}
    }
}

pub use imp::SilentCapturer;
