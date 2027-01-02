//! Wayland xdg-desktop-portal ScreenCast D-Bus session negotiation.

use futures_util::StreamExt;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::time::Instant;
use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};

use crate::core::sync::LockExt;

use super::{PwStream, SilentCapturer};

pub(super) async fn close_portal_session(conn: Option<zbus::Connection>, session_path: Option<String>) {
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

impl SilentCapturer {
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
            // pipewiresrc borrows the fd. PipeWire connects with its own duplicate.
            let remote = std::os::fd::OwnedFd::from(pw_fd);
            let raw_fd = remote.as_raw_fd();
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
                continue;
            };
            let Ok(pipeline) = elem.dynamic_cast::<gst::Pipeline>() else {
                continue;
            };
            let Some(appsink) = pipeline
                .by_name("sink")
                .and_then(|s| s.dynamic_cast::<gst_app::AppSink>().ok())
            else {
                let _ = pipeline.set_state(gst::State::Null);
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
                _remote: remote,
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

        let (old_streams, old_conn, old_sp) = {
            let mut guard = self.state.lock_safe();
            let prev_streams = std::mem::take(&mut guard.streams);
            let prev_conn = guard.dbus_conn.replace(conn);
            let prev_sp = guard.session_path.replace(sess_str);
            guard.streams = built_streams;
            guard.last_used = Instant::now();
            guard.restore_token = new_token.clone();
            guard.missing_monitor_auth = false;
            (prev_streams, prev_conn, prev_sp)
        };
        if !old_streams.is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                for old in old_streams {
                    let _ = old.pipeline.set_state(gst::State::Null);
                }
            })
            .await;
        }
        close_portal_session(old_conn, old_sp).await;
        if !new_token.is_empty() {
            crate::core::config::save_screencast_token(&new_token);
        } else {
            // Compositor did not return a restore_token (or user authorized without persistence):
            // schedule idle teardown so GNOME/KDE never keeps screen sharing alive forever.
            self.schedule_idle_stop();
        }
        Ok(new_token)
    }
}
