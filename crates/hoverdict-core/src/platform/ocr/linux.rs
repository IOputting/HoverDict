use futures_util::StreamExt;
use std::collections::HashMap;
use std::process::Command;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::{CapturedArea, CapturedFileOwnership};
use crate::core::cache::create_owned_temp_path;
use crate::platform::{desktop_env, is_wayland, which};

fn parse_slurp_rect(geom: &str) -> Option<[i32; 4]> {
    let (pos, sz) = geom.split_once(' ')?;
    let (xs, ys) = pos.split_once(',')?;
    let (ws, hs) = sz.split_once('x')?;
    Some([
        xs.trim().parse().ok()?,
        ys.trim().parse().ok()?,
        ws.trim().parse().ok()?,
        hs.trim().parse().ok()?,
    ])
}

pub(super) async fn capture_interactive_area() -> Option<CapturedArea> {
        if is_wayland()
            && matches!(desktop_env().as_str(), "sway" | "hyprland")
            && which("grim")
            && which("slurp")
        {
            let out = create_owned_temp_path("hd_ocr", "png").ok()?;
            let out_c = out.clone();
            let res = tokio::task::spawn_blocking(move || -> Option<Option<[i32; 4]>> {
                let g = Command::new("slurp").output().ok()?;
                if !g.status.success() {
                    return None;
                }
                let geom = String::from_utf8_lossy(&g.stdout).trim().to_string();
                let rect = parse_slurp_rect(&geom);
                let ok = Command::new("grim")
                    .args(["-g", &geom, out_c.to_str()?])
                    .status()
                    .ok()?
                    .success();
                ok.then_some(rect)
            })
            .await
            .ok()
            .flatten();
            // Once slurp+grim is available, a non-success means user cancelled (Esc/right-click);
            // return None directly instead of cascading into another screenshot tool.
            if res.is_none() {
                let _ = std::fs::remove_file(&out);
            }
            return res.map(|rect| CapturedArea {
                path: Some(out),
                file_ownership: CapturedFileOwnership::OwnedTemp,
                rgb: None,
                rect,
                rect_is_logical: true,
            });
        }

        if !is_wayland() && which("scrot") {
            let out = create_owned_temp_path("hd_ocr", "png").ok()?;
            let out_c = out.clone();
            let spawned_ok = tokio::task::spawn_blocking(move || {
                Command::new("scrot")
                    .args(["-s", out_c.to_str().unwrap_or("")])
                    .status()
                    .ok()
                    .map(|s| s.success())
            })
            .await
            .ok()
            .flatten();
            if let Some(ok) = spawned_ok {
                return if ok && out.exists() {
                    Some(CapturedArea {
                        path: Some(out),
                        file_ownership: CapturedFileOwnership::OwnedTemp,
                        rgb: None,
                        rect: None,
                        rect_is_logical: false,
                    })
                } else {
                    let _ = std::fs::remove_file(&out);
                    None
                };
            }
            let _ = std::fs::remove_file(&out);
        }

        // Try native area screenshot tools if installed (instant interactive region selection)
        if which("gnome-screenshot") {
            let out = create_owned_temp_path("hd_ocr", "png").ok()?;
            let out_c = out.clone();
            let spawned_ok = tokio::task::spawn_blocking(move || {
                Command::new("gnome-screenshot")
                    .args(["-a", "-f"])
                    .arg(&out_c)
                    .status()
                    .ok()
                    .map(|s| s.success())
            })
            .await
            .ok()
            .flatten();
            if let Some(ok) = spawned_ok {
                return if ok && out.exists() {
                    Some(CapturedArea {
                        path: Some(out),
                        file_ownership: CapturedFileOwnership::OwnedTemp,
                        rgb: None,
                        rect: None,
                        rect_is_logical: false,
                    })
                } else {
                    let _ = std::fs::remove_file(&out);
                    None
                };
            }
            let _ = std::fs::remove_file(&out);
        }

        if which("spectacle") {
            let out = create_owned_temp_path("hd_ocr", "png").ok()?;
            let out_c = out.clone();
            let spawned_ok = tokio::task::spawn_blocking(move || {
                Command::new("spectacle")
                    .args(["-b", "-n", "-r", "-o"])
                    .arg(&out_c)
                    .status()
                    .ok()
                    .map(|s| s.success())
            })
            .await
            .ok()
            .flatten();
            if let Some(ok) = spawned_ok {
                return if ok && out.exists() {
                    Some(CapturedArea {
                        path: Some(out),
                        file_ownership: CapturedFileOwnership::OwnedTemp,
                        rgb: None,
                        rect: None,
                        rect_is_logical: false,
                    })
                } else {
                    let _ = std::fs::remove_file(&out);
                    None
                };
            }
            let _ = std::fs::remove_file(&out);
        }

        // XDG Desktop Portal Screenshot (Ubuntu GNOME Wayland, KDE, X11)
        let conn = zbus::Connection::session().await.ok()?;
        let sender = conn
            .unique_name()?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let token = format!(
            "hd_shot_{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

        let req_proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            req_path.as_str(),
            "org.freedesktop.portal.Request",
        )
        .await
        .ok()?;
        let mut stream = req_proxy.receive_signal("Response").await.ok()?;

        let proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Screenshot",
        )
        .await
        .ok()?;
        let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
        opts.insert("handle_token", Value::from(token.as_str()));
        opts.insert("interactive", Value::from(true));
        let _: OwnedObjectPath = proxy.call("Screenshot", &("", opts)).await.ok()?;

        let msg = tokio::time::timeout(std::time::Duration::from_secs(60), stream.next())
            .await
            .ok()??;
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().ok()?;
        if code != 0 {
            return None;
        }
        let uri_str = results.get("uri").and_then(|v| {
            v.downcast_ref::<zbus::zvariant::Str>()
                .ok()
                .map(|s| s.as_str().to_string())
                .or_else(|| String::try_from(v.try_clone().ok()?).ok())
        })?;
        let parsed = url::Url::parse(&uri_str).ok()?;
        let path = parsed.to_file_path().ok()?;
        // Portal-returned URI may point to the user's Pictures/Screenshots directory;
        // mark External so HoverDict never deletes it.
        Some(CapturedArea {
            path: Some(path),
            file_ownership: CapturedFileOwnership::External,
            rgb: None,
            rect: None,
            rect_is_logical: false,
        })
}
