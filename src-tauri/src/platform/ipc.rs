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
fn read_port_and_token() -> Option<(u16, String)> {
    let raw = std::fs::read_to_string(runtime_socket_path()).ok()?;
    let mut lines = raw.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let token = lines.next().unwrap_or("").trim().to_string();
    Some((port, token))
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
        let Some((port, token)) = read_port_and_token() else {
            return false;
        };
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let ping = format!("{}\n", serde_json::json!({"action": "ping", "token": token}));
            if stream.write_all(ping.as_bytes()).is_ok() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                if reader.read_line(&mut line).is_ok() && line.contains("\"ok\":true") {
                    return true;
                }
            }
        }
        false
    }
}

pub fn send_command(action: &str, text: Option<&str>) -> bool {
    #[cfg(unix)]
    {
        let msg = match text {
            Some(t) => serde_json::json!({"action": action, "text": t}),
            None => serde_json::json!({"action": action}),
        };
        let payload = format!("{msg}\n");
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
        let Some((port, token)) = read_port_and_token() else {
            return false;
        };
        let msg = match text {
            Some(t) => serde_json::json!({"action": action, "text": t, "token": token}),
            None => serde_json::json!({"action": action, "token": token}),
        };
        let payload = format!("{msg}\n");
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            if stream.write_all(payload.as_bytes()).is_ok() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                return reader.read_line(&mut line).is_ok() && line.contains("\"ok\":true");
            }
        }
        false
    }
}

fn dispatch_line<F>(line: &str, expected_token: Option<&str>, on_command: &F) -> bool
where
    F: Fn(String, Option<String>),
{
    let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
        return false;
    };
    if let Some(expected) = expected_token {
        let got = val.get("token").and_then(|v| v.as_str()).unwrap_or("");
        if got != expected {
            return false;
        }
    }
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
    true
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
                        dispatch_line(&line, None, &on_command);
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
        let token = uuid::Uuid::new_v4().simple().to_string();
        if let Ok(addr) = listener.local_addr() {
            let _ = std::fs::write(runtime_socket_path(), format!("{}\n{}", addr.port(), token));
        }
        std::thread::Builder::new()
            .name("hoverdict-ipc".into())
            .spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut line = String::new();
                    let ok = BufReader::new((&stream).take(MAX_IPC_LINE_BYTES))
                        .read_line(&mut line)
                        .is_ok()
                        && dispatch_line(&line, Some(&token), &on_command);
                    let resp: &[u8] = if ok {
                        b"{\"ok\":true}\n"
                    } else {
                        b"{\"ok\":false}\n"
                    };
                    let _ = stream.write_all(resp);
                }
            })
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn dispatch_line_auth_and_normalization() {
        let received: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_c = received.clone();
        let handler = move |act: String, txt: Option<String>| {
            rec_c.lock().unwrap().push((act, txt));
        };

        // Valid command with dash-to-underscore normalization
        assert!(dispatch_line(
            r#"{"action":"show-mini","text":"hello","token":"sec123"}"#,
            Some("sec123"),
            &handler
        ));
        // Ping is accepted without dispatching a command
        assert!(dispatch_line(
            r#"{"action":"ping","token":"sec123"}"#,
            Some("sec123"),
            &handler
        ));
        // Wrong or missing token is rejected
        assert!(!dispatch_line(
            r#"{"action":"quit","token":"wrong"}"#,
            Some("sec123"),
            &handler
        ));
        assert!(!dispatch_line(
            r#"{"action":"quit"}"#,
            Some("sec123"),
            &handler
        ));
        // Invalid JSON is rejected
        assert!(!dispatch_line("not-json", None, &handler));

        let items = received.lock().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0], ("show_mini".to_string(), Some("hello".to_string())));
    }

    #[test]
    fn ipc_loopback_roundtrip() {
        use std::io::Read;

        let received: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_c = received.clone();
        let token = "tok_test_42".to_string();

        #[cfg(unix)]
        {
            let sock_path = std::env::temp_dir()
                .join(format!("hd_ipc_test_{}.sock", uuid::Uuid::new_v4().simple()));
            let _ = std::fs::remove_file(&sock_path);
            let listener = UnixListener::bind(&sock_path).expect("bind unix test socket");
            let tok_srv = token.clone();
            let srv = std::thread::spawn(move || {
                for mut stream in listener.incoming().take(2).flatten() {
                    let mut line = String::new();
                    let ok = BufReader::new((&stream).take(64 * 1024))
                        .read_line(&mut line)
                        .is_ok()
                        && dispatch_line(&line, Some(&tok_srv), &|a, t| {
                            rec_c.lock().unwrap().push((a, t));
                        });
                    let resp: &[u8] = if ok { b"{\"ok\":true}\n" } else { b"{\"ok\":false}\n" };
                    let _ = stream.write_all(resp);
                }
            });

            // 1. Valid request
            let mut c1 = UnixStream::connect(&sock_path).expect("connect c1");
            c1.write_all(b"{\"action\":\"query\",\"text\":\"rust\",\"token\":\"tok_test_42\"}\n")
                .unwrap();
            let mut r1 = String::new();
            BufReader::new(c1).read_line(&mut r1).unwrap();
            assert!(r1.contains("\"ok\":true"));

            // 2. Unauthorized request
            let mut c2 = UnixStream::connect(&sock_path).expect("connect c2");
            c2.write_all(b"{\"action\":\"quit\",\"token\":\"bad\"}\n")
                .unwrap();
            let mut r2 = String::new();
            BufReader::new(c2).read_line(&mut r2).unwrap();
            assert!(r2.contains("\"ok\":false"));

            srv.join().unwrap();
            let _ = std::fs::remove_file(&sock_path);
        }

        #[cfg(target_os = "windows")]
        {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind tcp test socket");
            let port = listener.local_addr().unwrap().port();
            let tok_srv = token.clone();
            let srv = std::thread::spawn(move || {
                for mut stream in listener.incoming().take(2).flatten() {
                    let mut line = String::new();
                    let ok = BufReader::new((&stream).take(64 * 1024))
                        .read_line(&mut line)
                        .is_ok()
                        && dispatch_line(&line, Some(&tok_srv), &|a, t| {
                            rec_c.lock().unwrap().push((a, t));
                        });
                    let resp: &[u8] = if ok { b"{\"ok\":true}\n" } else { b"{\"ok\":false}\n" };
                    let _ = stream.write_all(resp);
                }
            });

            // 1. Valid request
            let mut c1 = TcpStream::connect(("127.0.0.1", port)).expect("connect c1");
            c1.write_all(b"{\"action\":\"query\",\"text\":\"rust\",\"token\":\"tok_test_42\"}\n")
                .unwrap();
            let mut r1 = String::new();
            BufReader::new(c1).read_line(&mut r1).unwrap();
            assert!(r1.contains("\"ok\":true"));

            // 2. Unauthorized request
            let mut c2 = TcpStream::connect(("127.0.0.1", port)).expect("connect c2");
            c2.write_all(b"{\"action\":\"quit\",\"token\":\"bad\"}\n")
                .unwrap();
            let mut r2 = String::new();
            BufReader::new(c2).read_line(&mut r2).unwrap();
            assert!(r2.contains("\"ok\":false"));

            srv.join().unwrap();
        }

        let items = received.lock().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0], ("query".to_string(), Some("rust".to_string())));
    }
}
