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
    use std::os::unix::io::IntoRawFd;
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};

    use crate::core::cache::PIPEWIRE_IDLE_TIMEOUT;
    use crate::core::sync::LockExt;
    use crate::platform::{desktop_env, is_wayland, which};

struct PwStream {
    pipeline: gst::Pipeline,
    appsink: gst_app::AppSink,
    mon_x: i32,
    mon_y: i32,
    mon_w: i32,
    mon_h: i32,
    last_frame: Option<RgbImage>,
}

struct PwState {
    dbus_conn: Option<zbus::Connection>,
    session_path: Option<String>,
    streams: Vec<PwStream>,
    last_used: Instant,
    restore_token: String,
    missing_monitor_auth: bool,
}

async fn close_portal_session(conn: Option<zbus::Connection>, session_path: Option<String>) {
    if let (Some(c), Some(sp)) = (conn, session_path) {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            if let Ok(proxy) = zbus::Proxy::new(
                &c,
                "org.freedesktop.portal.Desktop",
                sp.as_str(),
                "org.freedesktop.portal.Session",
            )
            .await
            {
                let _: zbus::Result<()> = proxy.call("Close", &()).await;
            }
        })
        .await;
    }
}

fn sample_to_rgb(sample: &gst::Sample) -> Option<RgbImage> {
    let caps = sample.caps()?;
    let info = gst_video::VideoInfo::from_caps(caps).ok()?;
    let buf = sample.buffer()?;
    let map = buf.map_readable().ok()?;
    let w = info.width() as usize;
    let h = info.height() as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let stride = info.stride()[0] as usize;
    let data = map.as_slice();
    let mut rgb = Vec::with_capacity(w * h * 3);
    match info.format() {
        gst_video::VideoFormat::Rgb => {
            let row_bytes = w * 3;
            for y in 0..h {
                let start = y * stride;
                if start + row_bytes <= data.len() {
                    rgb.extend_from_slice(&data[start..start + row_bytes]);
                }
            }
        }
        gst_video::VideoFormat::Bgr => {
            let row_bytes = w * 3;
            for y in 0..h {
                let start = y * stride;
                if start + row_bytes <= data.len() {
                    for px in data[start..start + row_bytes].as_chunks::<3>().0 {
                        rgb.push(px[2]);
                        rgb.push(px[1]);
                        rgb.push(px[0]);
                    }
                }
            }
        }
        gst_video::VideoFormat::Bgrx | gst_video::VideoFormat::Bgra => {
            let row_bytes = w * 4;
            for y in 0..h {
                let start = y * stride;
                if start + row_bytes <= data.len() {
                    for px in data[start..start + row_bytes].as_chunks::<4>().0 {
                        rgb.push(px[2]);
                        rgb.push(px[1]);
                        rgb.push(px[0]);
                    }
                }
            }
        }
        gst_video::VideoFormat::Rgbx | gst_video::VideoFormat::Rgba => {
            let row_bytes = w * 4;
            for y in 0..h {
                let start = y * stride;
                if start + row_bytes <= data.len() {
                    for px in data[start..start + row_bytes].as_chunks::<4>().0 {
                        rgb.push(px[0]);
                        rgb.push(px[1]);
                        rgb.push(px[2]);
                    }
                }
            }
        }
        _ => return None,
    }
    RgbImage::from_raw(w as u32, h as u32, rgb)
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
        async fn call_portal(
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

        // 2. SelectSources (monitors, multiple allowed for multi-display, cursor hidden, persist_mode=2)
        let t2 = format!("ed_ss_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let mut opts2: HashMap<&str, Value<'_>> = HashMap::new();
        opts2.insert("handle_token", Value::from(t2.as_str()));
        opts2.insert("types", Value::from(1u32));
        opts2.insert("multiple", Value::from(true));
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

        // Extract all PipeWire streams with their monitor geometry (position & size)
        let streams_val = r3.get("streams").ok_or("no streams in Start response")?;
        let owned_streams = streams_val
            .try_clone()
            .map_err(|e| format!("streams clone: {e}"))?;
        let raw_streams: Vec<(u32, HashMap<String, OwnedValue>)> = owned_streams
            .try_into()
            .map_err(|e| format!("streams decode: {e}"))?;
        if raw_streams.is_empty() {
            return Err("empty streams".into());
        }

        // 4 & 5. Open an independent PipeWire remote socket PER stream and build a lightweight
        // GStreamer pipeline for each monitor.
        // CRITICAL: Never `dup()` a single `OpenPipeWireRemote` fd across multiple `pipewiresrc`
        // pipelines — `dup()` shares the same underlying Unix socket, so concurrent `pipewiresrc`
        // elements race on PipeWire protocol frames and the 2nd monitor fails to deliver frames!
        // The session auto-closes after PIPEWIRE_IDLE_TIMEOUT (10s) so GNOME never keeps
        // screen sharing active in the background.
        let mut built_streams = Vec::with_capacity(raw_streams.len());
        for (node_id, props) in raw_streams {
            let empty: HashMap<&str, Value<'_>> = HashMap::new();
            let pw_fd: OwnedFd = match proxy
                .call("OpenPipeWireRemote", &(&sess_path, empty))
                .await
            {
                Ok(fd) => fd,
                Err(e) => {
                    crate::core::log::warn(
                        "screencast",
                        &format!("OpenPipeWireRemote failed for node={node_id}: {e}"),
                    );
                    continue;
                }
            };
            let raw_fd = std::os::fd::OwnedFd::from(pw_fd).into_raw_fd();
            let (mon_x, mon_y) = props
                .get("position")
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| <(i32, i32)>::try_from(v).ok())
                .unwrap_or((0, 0));
            let (mon_w, mon_h) = props
                .get("size")
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| <(i32, i32)>::try_from(v).ok())
                .unwrap_or((0, 0));

            let direct_desc = format!(
                "pipewiresrc fd={raw_fd} path={node_id} do-timestamp=true ! \
                 video/x-raw,format={{BGRx,BGRA,RGBx,RGBA,RGB,BGR}} ! \
                 appsink name=sink max-buffers=1 drop=true sync=false"
            );
            let fallback_desc = format!(
                "pipewiresrc fd={raw_fd} path={node_id} do-timestamp=true ! \
                 videoconvert ! video/x-raw,format=RGB ! \
                 appsink name=sink max-buffers=1 drop=true sync=false"
            );
            let Ok(elem) = gst::parse::launch(&direct_desc)
                .or_else(|_| gst::parse::launch(&fallback_desc))
            else {
                unsafe { libc::close(raw_fd) };
                continue;
            };
            let Ok(pipeline) = elem.dynamic_cast::<gst::Pipeline>() else {
                unsafe { libc::close(raw_fd) };
                continue;
            };
            let Some(appsink) = pipeline
                .by_name("sink")
                .and_then(|s| s.dynamic_cast::<gst_app::AppSink>().ok())
            else {
                let _ = pipeline.set_state(gst::State::Null);
                unsafe { libc::close(raw_fd) };
                continue;
            };
            if pipeline.set_state(gst::State::Playing).is_err() {
                let _ = pipeline.set_state(gst::State::Null);
                continue;
            }
            crate::core::log::info(
                "screencast",
                &format!("started stream node={node_id} geom=({mon_x},{mon_y} {mon_w}x{mon_h})"),
            );
            built_streams.push(PwStream {
                pipeline,
                appsink,
                mon_x,
                mon_y,
                mon_w,
                mon_h,
                last_frame: None,
            });
        }
        if built_streams.is_empty() {
            return Err("failed to start any PipeWire stream".into());
        }

        let (old_conn, old_sp) = {
            let mut guard = self.state.lock_safe();
            for old in guard.streams.drain(..) {
                let _ = old.pipeline.set_state(gst::State::Null);
            }
            let prev_conn = guard.dbus_conn.replace(conn);
            let prev_sp = guard.session_path.replace(sess_str);
            guard.streams = built_streams;
            guard.last_used = Instant::now();
            guard.restore_token = new_token.clone();
            guard.missing_monitor_auth = false;
            (prev_conn, prev_sp)
        };
        close_portal_session(old_conn, old_sp).await;
        if !new_token.is_empty() {
            crate::core::config::save_screencast_token(&new_token);
        }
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
        let rw = rw.max(16);
        let rh = rh.max(12);
        let cx = rx + rw / 2;
        let cy = ry + rh / 2;

        // 1. wlroots (Sway / Hyprland) — grim natively supports negative multi-monitor coordinates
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

        // 2. GNOME / KDE Wayland via on-demand PipeWire ScreenCast (multi-monitor aware)
        if is_wayland() {
            self.ensure_session_started().await?;
            let (frame, mx, my, mw, mh) = self.grab_stream_for_point(cx, cy, screen_w, screen_h).await?;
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
                &frame,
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
            if let Ok(out) = Command::new("import")
                .args(["-window", "root", "-crop", &format!("{rw}x{rh}+{crx}+{cry}"), "png:-"])
                .output()
            {
                if out.status.success() {
                    if let Ok(img) = image::load_from_memory(&out.stdout) {
                        return Some((img.to_rgb8(), crx, cry, 1.0, 1.0));
                    }
                }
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
                    Ok(new_tok) => {
                        if !new_tok.is_empty() {
                            let mut cfg = crate::core::config::AppConfig::load();
                            if cfg.screencast_restore_token != new_tok {
                                cfg.screencast_restore_token = new_tok;
                                let _ = cfg.save();
                            }
                        }
                        return Some(());
                    }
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

    async fn grab_stream_for_point(
        &self,
        cx: i32,
        cy: i32,
        screen_w: i32,
        screen_h: i32,
    ) -> Option<(RgbImage, i32, i32, i32, i32)> {
        let state = self.state.clone();
        let res = tokio::task::spawn_blocking(move || {
            let (idx, appsink, has_cached, mx, my, mw, mh) = {
                let mut g = state.lock_safe();
                if g.streams.is_empty() {
                    return None;
                }
                g.last_used = Instant::now();
                let exact_idx = g.streams.iter().position(|s| {
                    s.mon_w > 0
                        && s.mon_h > 0
                        && cx >= s.mon_x
                        && cx < s.mon_x + s.mon_w
                        && cy >= s.mon_y
                        && cy < s.mon_y + s.mon_h
                });
                let picked_idx = if let Some(idx) = exact_idx {
                    g.missing_monitor_auth = false;
                    idx
                } else {
                    let any_has_geom = g.streams.iter().any(|s| s.mon_w > 0 && s.mon_h > 0);
                    if any_has_geom {
                        // Cursor is on a monitor that wasn't selected in the ScreenCast portal
                        // (e.g. user authorized only the primary screen or plugged in a 2nd monitor).
                        // Do NOT silently crop the wrong monitor — signal re-authorization instead.
                        g.missing_monitor_auth = true;
                        crate::core::log::warn(
                            "screencast",
                            &format!(
                                "point ({cx},{cy}) outside all {} authorized PipeWire stream(s)",
                                g.streams.len()
                            ),
                        );
                        return None;
                    }
                    g.missing_monitor_auth = false;
                    0
                };
                let s = &g.streams[picked_idx];
                let eff_w = if s.mon_w > 0 { s.mon_w } else { screen_w };
                let eff_h = if s.mon_h > 0 { s.mon_h } else { screen_h };
                (
                    picked_idx,
                    s.appsink.clone(),
                    s.last_frame.is_some(),
                    s.mon_x,
                    s.mon_y,
                    eff_w,
                    eff_h,
                )
            };

            let initial_wait = if has_cached {
                gst::ClockTime::from_mseconds(40)
            } else {
                gst::ClockTime::from_mseconds(1200)
            };
            let mut latest = appsink.try_pull_sample(initial_wait);
            for _ in 0..3 {
                match appsink.try_pull_sample(gst::ClockTime::from_mseconds(5)) {
                    Some(newer) => latest = Some(newer),
                    None => break,
                }
            }

            if let Some(sample) = latest {
                if let Some(img) = sample_to_rgb(&sample) {
                    let mut g = state.lock_safe();
                    g.last_used = Instant::now();
                    if let Some(s) = g.streams.get_mut(idx) {
                        s.last_frame = Some(img.clone());
                    }
                    let out_w = if mw > 0 { mw } else { img.width() as i32 };
                    let out_h = if mh > 0 { mh } else { img.height() as i32 };
                    return Some((img, mx, my, out_w, out_h));
                }
            }
            let g = state.lock_safe();
            let img = g.streams.get(idx).and_then(|s| s.last_frame.clone())?;
            let out_w = if mw > 0 { mw } else { img.width() as i32 };
            let out_h = if mh > 0 { mh } else { img.height() as i32 };
            Some((img, mx, my, out_w, out_h))
        })
        .await
        .ok()
        .flatten();

        // Hover OCR: keep the PipeWire stream warm for 2s so rapid consecutive word hovers
        // stay instant (~40ms), then automatically tear it down once idle.
        if !self.restore_token().is_empty() {
            self.schedule_idle_stop_after(std::time::Duration::from_secs(2));
        } else if res.is_some() {
            self.schedule_idle_stop();
        }
        res
    }

    pub fn purge_stale_frame(&self) {
        let mut g = self.state.lock_safe();
        if !g.streams.is_empty() && g.last_used.elapsed() >= PIPEWIRE_IDLE_TIMEOUT {
            for s in g.streams.drain(..) {
                let _ = s.pipeline.set_state(gst::State::Null);
            }
            g.dbus_conn = None;
            g.session_path = None;
        }
    }

    /// Grab a full-screen frame from EVERY authorized PipeWire monitor stream so OCR snip
    /// can open an interactive overlay across all displays simultaneously.
    pub async fn grab_all_frames(
        &self,
        screen_w: i32,
        screen_h: i32,
    ) -> Option<Vec<(RgbImage, i32, i32, i32, i32)>> {
        if !is_wayland() || matches!(desktop_env().as_str(), "sway" | "hyprland") {
            return None;
        }
        self.ensure_session_started().await?;
        let state = self.state.clone();
        let res = tokio::task::spawn_blocking(move || {
            type FrameTarget = (usize, gst_app::AppSink, bool, i32, i32, i32, i32);
            let targets: Vec<FrameTarget> = {
                let mut g = state.lock_safe();
                if g.streams.is_empty() {
                    return None;
                }
                g.last_used = Instant::now();
                g.streams
                    .iter()
                    .enumerate()
                    .map(|(idx, s)| {
                        let eff_w = if s.mon_w > 0 { s.mon_w } else { screen_w };
                        let eff_h = if s.mon_h > 0 { s.mon_h } else { screen_h };
                        (
                            idx,
                            s.appsink.clone(),
                            s.last_frame.is_some(),
                            s.mon_x,
                            s.mon_y,
                            eff_w,
                            eff_h,
                        )
                    })
                    .collect()
            };

            type CapturedFrame = (RgbImage, i32, i32, i32, i32);
            let mut results: Vec<Option<CapturedFrame>> =
                vec![None; targets.len()];
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(targets.len());
                for (slot, (idx, appsink, has_cached, mx, my, mw, mh)) in
                    targets.into_iter().enumerate()
                {
                    let state_c = state.clone();
                    handles.push((
                        slot,
                        s.spawn(move || {
                            let initial_wait = if has_cached {
                                gst::ClockTime::from_mseconds(60)
                            } else {
                                gst::ClockTime::from_mseconds(2200)
                            };
                            let mut latest = appsink.try_pull_sample(initial_wait);
                            for _ in 0..3 {
                                match appsink.try_pull_sample(gst::ClockTime::from_mseconds(5)) {
                                    Some(newer) => latest = Some(newer),
                                    None => break,
                                }
                            }
                            let img_opt = if let Some(sample) = latest {
                                if let Some(img) = sample_to_rgb(&sample) {
                                    let mut g = state_c.lock_safe();
                                    g.last_used = Instant::now();
                                    if let Some(st) = g.streams.get_mut(idx) {
                                        st.last_frame = Some(img.clone());
                                    }
                                    Some(img)
                                } else {
                                    let g = state_c.lock_safe();
                                    g.streams.get(idx).and_then(|st| st.last_frame.clone())
                                }
                            } else {
                                let g = state_c.lock_safe();
                                g.streams.get(idx).and_then(|st| st.last_frame.clone())
                            };
                            img_opt.map(|img| {
                                let out_w = if mw > 0 { mw } else { img.width() as i32 };
                                let out_h = if mh > 0 { mh } else { img.height() as i32 };
                                (img, mx, my, out_w, out_h)
                            })
                        }),
                    ));
                }
                for (slot, h) in handles {
                    if let Ok(item) = h.join() {
                        results[slot] = item;
                    }
                }
            });
            let out: Vec<_> = results.into_iter().flatten().collect();
            if out.is_empty() {
                None
            } else {
                Some(out)
            }
        })
        .await
        .ok()
        .flatten();

        if !self.restore_token().is_empty() {
            self.schedule_idle_stop_after(std::time::Duration::from_secs(2));
        } else if res.is_some() {
            self.schedule_idle_stop();
        }
        res
    }

    pub fn stop(&self) {
        let mut g = self.state.lock_safe();
        for s in g.streams.drain(..) {
            let _ = s.pipeline.set_state(gst::State::Null);
        }
        g.dbus_conn = None;
        g.session_path = None;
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
                for px in bgra.as_chunks::<4>().0 {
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
        pub async fn release_if_restorable(&self) {}
        pub fn purge_stale_frame(&self) {}
        pub fn stop(&self) {}
    }
}

#[cfg(target_os = "macos")]
mod imp {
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
}

#[cfg(target_os = "macos")]
pub use imp::ensure_screen_capture_permission;
pub use imp::SilentCapturer;
