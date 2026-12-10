//! Single-instance IPC: Unix domain socket on Linux/macOS, localhost loopback TCP on Windows.

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use crate::core::config::runtime_socket_path;

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

#[cfg(target_os = "windows")]
use std::net::{TcpListener, TcpStream};

#[cfg(target_os = "windows")]
fn read_port() -> Option<u16> {
    std::fs::read_to_string(runtime_socket_path())
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

pub fn is_instance_running() -> bool {
    #[cfg(unix)]
    {
        let path = runtime_socket_path();
        if !path.exists() {
            return false;
        }
        if let Ok(mut stream) = UnixStream::connect(&path) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            if stream.write_all(b"{\"action\":\"ping\"}\n").is_ok() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                if reader.read_line(&mut line).is_ok() && line.contains("ok") {
                    return true;
                }
            }
        }
        false
    }

    #[cfg(target_os = "windows")]
    {
        let Some(port) = read_port() else {
            return false;
        };
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            if stream.write_all(b"{\"action\":\"ping\"}\n").is_ok() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                if reader.read_line(&mut line).is_ok() && line.contains("ok") {
                    return true;
                }
            }
        }
        false
    }
}

pub fn send_command(action: &str, text: Option<&str>) -> bool {
    let msg = match text {
        Some(t) => serde_json::json!({"action": action, "text": t}),
        None => serde_json::json!({"action": action}),
    };
    let payload = format!("{msg}\n");

    #[cfg(unix)]
    {
        let path = runtime_socket_path();
        if let Ok(mut stream) = UnixStream::connect(&path) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            if stream.write_all(payload.as_bytes()).is_ok() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                return reader.read_line(&mut line).is_ok() && line.contains("ok");
            }
        }
        false
    }

    #[cfg(target_os = "windows")]
    {
        let Some(port) = read_port() else {
            return false;
        };
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            if stream.write_all(payload.as_bytes()).is_ok() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                return reader.read_line(&mut line).is_ok() && line.contains("ok");
            }
        }
        false
    }
}

fn dispatch_line<F>(line: &str, on_command: &F)
where
    F: Fn(String, Option<String>),
{
    if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
        let action = val
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .replace('-', "_");
        let text = val
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if !action.is_empty() && action != "ping" {
            on_command(action, text);
        }
    }
}

pub fn start_server<F>(on_command: F) -> bool
where
    F: Fn(String, Option<String>) + Send + Sync + 'static,
{
    use std::io::Read;
    const MAX_IPC_LINE_BYTES: u64 = 64 * 1024;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = runtime_socket_path();
        if path.exists() {
            if is_instance_running() {
                return false;
            }
            let _ = std::fs::remove_file(&path);
        }
        let Ok(listener) = UnixListener::bind(&path) else {
            return false;
        };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        std::thread::Builder::new()
            .name("hoverdict-ipc".into())
            .spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut line = String::new();
                    if BufReader::new((&stream).take(MAX_IPC_LINE_BYTES))
                        .read_line(&mut line)
                        .is_ok()
                    {
                        dispatch_line(&line, &on_command);
                    }
                    let _ = stream.write_all(b"{\"ok\":true}\n");
                }
            })
            .is_ok()
    }

    #[cfg(target_os = "windows")]
    {
        if is_instance_running() {
            return false;
        }
        let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)) else {
            return false;
        };
        if let Ok(addr) = listener.local_addr() {
            let _ = std::fs::write(runtime_socket_path(), addr.port().to_string());
        }
        std::thread::Builder::new()
            .name("hoverdict-ipc".into())
            .spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut line = String::new();
                    if BufReader::new((&stream).take(MAX_IPC_LINE_BYTES))
                        .read_line(&mut line)
                        .is_ok()
                    {
                        dispatch_line(&line, &on_command);
                    }
                    let _ = stream.write_all(b"{\"ok\":true}\n");
                }
            })
            .is_ok()
    }
}
