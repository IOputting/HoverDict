use futures_util::StreamExt;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::platform::{desktop_env, is_wayland, which};

pub(super) async fn capture_interactive_area() -> Option<PathBuf> {
        if is_wayland()
            && matches!(desktop_env().as_str(), "sway" | "hyprland")
            && which("grim")
            && which("slurp")
        {
            if let Ok(g) = Command::new("slurp").output() {
                if g.status.success() {
                    let geom = String::from_utf8_lossy(&g.stdout).trim().to_string();
                    let out = std::env::temp_dir()
                        .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
                    if Command::new("grim")
                        .args(["-g", &geom, out.to_str()?])
                        .status()
                        .ok()?
                        .success()
                    {
                        return Some(out);
                    }
                }
            }
        }

        if !is_wayland() && which("scrot") {
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            if Command::new("scrot")
                .args(["-s", out.to_str()?])
                .status()
                .ok()?
                .success()
            {
                return Some(out);
            }
        }

        // Try native area screenshot tools if installed (instant interactive region selection)
        if which("gnome-screenshot") {
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            let out_c = out.clone();
            let ok = tokio::task::spawn_blocking(move || {
                Command::new("gnome-screenshot")
                    .args(["-a", "-f"])
                    .arg(&out_c)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false);
            if ok && out.exists() {
                return Some(out);
            }
        }

        if which("spectacle") {
            let out = std::env::temp_dir()
                .join(format!("hd_ocr_{}.png", uuid::Uuid::new_v4().simple()));
            let out_c = out.clone();
            let ok = tokio::task::spawn_blocking(move || {
                Command::new("spectacle")
                    .args(["-b", "-n", "-r", "-o"])
                    .arg(&out_c)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false);
            if ok && out.exists() {
                return Some(out);
            }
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
        parsed.to_file_path().ok()
}
