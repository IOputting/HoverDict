//! Single-instance local IPC:
//! - Unix (Linux/macOS): `0o600` Unix domain socket with concurrent per-connection workers.
//! - Windows: per-user Named Pipe (`\\.\pipe\hoverdict-<SID>`) with explicit current-user DACL,
//!   `first_pipe_instance` atomic single-instance lock, `reject_remote_clients`, and async
//!   concurrent connection handling.

use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

const MAX_IPC_LINE_BYTES: u64 = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const PING_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_CONCURRENT_CONNS: usize = 32;

const OK_RESPONSE: &[u8] = b"{\"ok\":true}\n";
const ERR_RESPONSE: &[u8] = b"{\"ok\":false}\n";

fn parse_ok_response(line: &str) -> bool {
    serde_json::from_str::<Value>(line.trim())
        .ok()
        .and_then(|v| v.get("ok").and_then(|ok| ok.as_bool()))
        .unwrap_or(false)
}

const UNKNOWN_RESPONSE: &[u8] = b"{\"ok\":false,\"error\":\"unknown_command\"}\n";
const INVALID_RESPONSE: &[u8] = b"{\"ok\":false,\"error\":\"invalid_arguments\"}\n";

enum Command {
    Ping,
    Query,
    Action,
    #[cfg(target_os = "macos")]
    Probe,
}

fn parse_command(action: &str, text: Option<&str>) -> Result<Command, &'static str> {
    if format_request(action, text).len() as u64 > MAX_IPC_LINE_BYTES {
        return Err("command too large");
    }
    match action.trim().replace('-', "_").as_str() {
        "query" if text.is_none_or(|s| s.trim().is_empty()) => Err("query requires text"),
        "query" => Ok(Command::Query),
        "ping" => Ok(Command::Ping),
        "toggle_mini" | "show_mini" | "translate_selection" | "lookup_selection"
        | "ocr_translate" | "ocr_silent" | "screenshot_copy" | "ocr_refresh_last"
        | "toggle_hover_free" | "settings" | "quit" => Ok(Command::Action),
        #[cfg(target_os = "linux")]
        "grant_input_perm" => Ok(Command::Action),
        #[cfg(target_os = "macos")]
        "update_probe" if text.and_then(|s| s.parse::<u32>().ok()).is_some() => Ok(Command::Probe),
        #[cfg(target_os = "macos")]
        "update_probe" => Err("update_probe requires a process id"),
        _ => Err("unknown command"),
    }
}

/// Validate before starting a hidden instance. Success acknowledges acceptance only.
pub fn validate_command(action: &str, text: Option<&str>) -> Result<(), &'static str> {
    parse_command(action, text).map(|_| ())
}

#[cfg(test)]
fn dispatch_line<F: Fn(String, Option<String>)>(line: &str, on_command: &F) -> bool {
    dispatch_reply(line, on_command) == OK_RESPONSE
}

fn dispatch_reply<F>(line: &str, on_command: &F) -> &'static [u8]
where
    F: Fn(String, Option<String>),
{
    let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
        return INVALID_RESPONSE;
    };
    let action = val
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .replace('-', "_");
    if action.is_empty() {
        return INVALID_RESPONSE;
    }
    let text = val
        .get("text")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if val.get("text").is_some_and(|v| !v.is_string()) {
        return INVALID_RESPONSE;
    }
    match parse_command(&action, text.as_deref()) {
        Ok(Command::Ping) => {}
        #[cfg(target_os = "macos")]
        Ok(Command::Probe) => {
            if text.as_deref().and_then(|s| s.parse::<u32>().ok()) != Some(std::process::id()) {
                return INVALID_RESPONSE;
            }
        }
        Ok(Command::Query | Command::Action) => on_command(action, text),
        Err("unknown command") => return UNKNOWN_RESPONSE,
        Err(_) => return INVALID_RESPONSE,
    }
    OK_RESPONSE
}

fn format_request(action: &str, text: Option<&str>) -> String {
    let msg = match text {
        Some(t) => serde_json::json!({"action": action, "text": t}),
        None => serde_json::json!({"action": action}),
    };
    format!("{msg}\n")
}

/// Remove any filesystem IPC artifact on shutdown (Unix socket file; no-op on Windows).
pub fn cleanup_runtime() {
    #[cfg(unix)]
    imp::stop_server();
}

#[cfg(unix)]
mod imp {
    use super::*;
    use crate::core::config::runtime_socket_path;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct ConnGuard(Arc<AtomicUsize>);
    impl Drop for ConnGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub(super) fn send_request_to(path: &Path, payload: &str, timeout: Duration) -> bool {
        let Ok(mut stream) = UnixStream::connect(path) else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        if stream.write_all(payload.as_bytes()).is_err() {
            return false;
        }
        let mut line = String::new();
        let mut reader = BufReader::new(stream.take(MAX_IPC_LINE_BYTES));
        reader.read_line(&mut line).is_ok() && parse_ok_response(&line)
    }

    pub(super) fn is_instance_running() -> bool {
        let path = runtime_socket_path();
        if !path.exists() {
            return false;
        }
        send_request_to(&path, &format_request("ping", None), PING_TIMEOUT)
    }

    pub(super) fn send_command(action: &str, text: Option<&str>) -> bool {
        let path = runtime_socket_path();
        send_request_to(&path, &format_request(action, text), IO_TIMEOUT)
    }

    fn handle_unix_client<F>(mut stream: UnixStream, on_command: Arc<F>)
    where
        F: Fn(String, Option<String>) + Send + Sync + 'static,
    {
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let mut line = String::new();
        let read_ok = BufReader::new((&stream).take(MAX_IPC_LINE_BYTES))
            .read_line(&mut line)
            .is_ok();
        let resp = if read_ok && line.ends_with('\n') {
            dispatch_reply(&line, on_command.as_ref())
        } else {
            ERR_RESPONSE
        };
        let _ = stream.write_all(resp);
    }

    pub(super) fn serve_unix<F>(
        listener: UnixListener,
        on_command: Arc<F>,
        stop: Option<Arc<AtomicBool>>,
    ) where
        F: Fn(String, Option<String>) + Send + Sync + 'static,
    {
        let active = Arc::new(AtomicUsize::new(0));
        while !stop.as_ref().is_some_and(|s| s.load(Ordering::Acquire)) {
            use std::os::fd::AsRawFd;
            let mut fd = libc::pollfd {
                fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0,
            };
            // Bounded wait lets shutdown join the listener even with no clients.
            if unsafe { libc::poll(&mut fd, 1, 200) } <= 0 { continue }
            let Ok((stream, _)) = listener.accept() else { continue };
            if stop.as_ref().is_some_and(|s| s.load(Ordering::Acquire)) { break }
            if stream.set_nonblocking(false).is_err() { continue }
            let prev = active.fetch_add(1, Ordering::AcqRel);
            if prev >= MAX_CONCURRENT_CONNS {
                active.fetch_sub(1, Ordering::AcqRel);
                let mut stream = stream;
                let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                let _ = stream.write_all(ERR_RESPONSE);
                continue;
            }
            let guard = ConnGuard(active.clone());
            let handler = on_command.clone();
            let _ = std::thread::Builder::new()
                .name("hoverdict-ipc-conn".into())
                .spawn(move || {
                    let _guard = guard;
                    handle_unix_client(stream, handler);
                });
        }
    }

    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    struct Endpoint {
        _lock: std::fs::File,
        path: std::path::PathBuf,
        dev: u64,
        ino: u64,
    }
    impl Drop for Endpoint {
        fn drop(&mut self) {
            if let Ok(m) = std::fs::symlink_metadata(&self.path) {
                if m.file_type().is_socket() && (m.dev(), m.ino()) == (self.dev, self.ino) {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }
    }
    struct Server {
        stop: Arc<AtomicBool>,
        join: std::thread::JoinHandle<()>,
    }
    static SERVER: std::sync::Mutex<Option<Server>> = std::sync::Mutex::new(None);

    pub(super) fn stop_server() {
        let server = SERVER.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(server) = server {
            server.stop.store(true, Ordering::Release);
            let _ = server.join.join();
        }
    }

    pub(super) fn start_server<F>(on_command: F) -> bool
    where
        F: Fn(String, Option<String>) + Send + Sync + 'static,
    {
        let path = runtime_socket_path();
        let mut slot = SERVER.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() { return false }
        let Ok(lock) = std::fs::OpenOptions::new().read(true).write(true)
            .create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW)
            .open(path.with_extension("sock.lock")) else { return false };
        if lock.try_lock().is_err() { return false }
        // An older build may have no lock. Only ECONNREFUSED proves a stale socket.
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::getuid() } {
                return false;
            }
            match UnixStream::connect(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
                _ => return false,
            }
            if std::fs::remove_file(&path).is_err() { return false }
        }
        let Ok(listener) = UnixListener::bind(&path) else { return false };
        let Ok(meta) = std::fs::symlink_metadata(&path) else { return false };
        let owner = Endpoint { _lock: lock, path: path.clone(), dev: meta.dev(), ino: meta.ino() };
        if std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).is_err()
            || listener.set_nonblocking(true).is_err() { return false }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let Ok(join) = std::thread::Builder::new().name("hoverdict-ipc".into()).spawn(move || {
            let _owner = owner;
            serve_unix(listener, Arc::new(on_command), Some(flag));
        }) else { return false };
        *slot = Some(Server { stop, join });
        true
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::mpsc;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
    use tokio::sync::{oneshot, Semaphore};
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_PIPE_BUSY, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub(super) struct OwnedSecurityDescriptor(*mut c_void);

    // SAFETY: The Win32 self-relative security descriptor buffer allocated by
    // ConvertStringSecurityDescriptorToSecurityDescriptorW is immutable once created
    // and only freed via LocalFree on Drop.
    unsafe impl Send for OwnedSecurityDescriptor {}
    unsafe impl Sync for OwnedSecurityDescriptor {}

    impl OwnedSecurityDescriptor {
        pub(super) fn for_user_sid(sid: &str) -> Option<Self> {
            // Protected DACL granting Generic All exclusively to the current user SID.
            let sddl = format!("D:P(A;;GA;;;{sid})\0");
            let wide: Vec<u16> = sddl.encode_utf16().collect();
            let mut sd: *mut c_void = null_mut();
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    null_mut(),
                )
            };
            if ok != 0 && !sd.is_null() {
                Some(Self(sd))
            } else {
                None
            }
        }

        fn as_ptr(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    pub(super) fn current_user_sid() -> Option<String> {
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut len: u32 = 0;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
            if len == 0 {
                CloseHandle(token);
                return None;
            }
            let mut buf = vec![0u8; len as usize];
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                len,
                &mut len,
            );
            CloseHandle(token);
            if ok == 0 {
                return None;
            }
            let token_user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut sid_ptr: *mut u16 = null_mut();
            if ConvertSidToStringSidW(token_user.User.Sid, &mut sid_ptr) == 0 || sid_ptr.is_null() {
                return None;
            }
            let mut n = 0usize;
            while *sid_ptr.add(n) != 0 {
                n += 1;
            }
            let slice = std::slice::from_raw_parts(sid_ptr, n);
            let sid = String::from_utf16_lossy(slice);
            LocalFree(sid_ptr as *mut c_void);
            if sid.is_empty() {
                None
            } else {
                Some(sid)
            }
        }
    }

    fn default_pipe_name_and_sd() -> (String, Option<OwnedSecurityDescriptor>) {
        if let Some(sid) = current_user_sid() {
            let sd = OwnedSecurityDescriptor::for_user_sid(&sid);
            (format!(r"\\.\pipe\hoverdict-{sid}"), sd)
        } else {
            let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
            let clean: String = user
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            (format!(r"\\.\pipe\hoverdict-{clean}"), None)
        }
    }

    pub(super) fn create_pipe_instance(
        pipe_name: &str,
        first: bool,
        sd: Option<&OwnedSecurityDescriptor>,
    ) -> std::io::Result<NamedPipeServer> {
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first).reject_remote_clients(true);
        if let Some(sd) = sd {
            let mut sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.as_ptr(),
                bInheritHandle: 0,
            };
            unsafe {
                opts.create_with_security_attributes_raw(
                    pipe_name,
                    &mut sa as *mut SECURITY_ATTRIBUTES as *mut c_void,
                )
            }
        } else {
            opts.create(pipe_name)
        }
    }

    async fn handle_windows_client<F>(
        stream: NamedPipeServer,
        on_command: Arc<F>,
        _permit: tokio::sync::OwnedSemaphorePermit,
    ) where
        F: Fn(String, Option<String>) + Send + Sync + 'static,
    {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut reader = BufReader::new(read_half.take(MAX_IPC_LINE_BYTES));
        let mut line = String::new();
        let read_ok = tokio::time::timeout(IO_TIMEOUT, reader.read_line(&mut line))
            .await
            .ok()
            .and_then(Result::ok)
            .is_some();

        let resp = if read_ok && line.ends_with('\n') {
            let handler = on_command.clone();
            tokio::task::spawn_blocking(move || dispatch_reply(&line, handler.as_ref()))
                .await
                .unwrap_or(ERR_RESPONSE)
        } else {
            ERR_RESPONSE
        };

        let _ = tokio::time::timeout(IO_TIMEOUT, async {
            let _ = write_half.write_all(resp).await;
            let _ = write_half.flush().await;
        })
        .await;
    }

    pub(super) async fn serve_windows_pipe<F>(
        mut server: NamedPipeServer,
        pipe_name: String,
        sd: Option<OwnedSecurityDescriptor>,
        on_command: Arc<F>,
        mut shutdown: Option<oneshot::Receiver<()>>,
    ) where
        F: Fn(String, Option<String>) + Send + Sync + 'static,
    {
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS));
        loop {
            let connect_res = match shutdown.as_mut() {
                Some(rx) => {
                    tokio::select! {
                        _ = rx => break,
                        res = server.connect() => res,
                    }
                }
                None => server.connect().await,
            };
            if connect_res.is_err() {
                match create_pipe_instance(&pipe_name, false, sd.as_ref()) {
                    Ok(next) => {
                        server = next;
                        continue;
                    }
                    Err(_) => break,
                }
            }
            let next_server = match create_pipe_instance(&pipe_name, false, sd.as_ref()) {
                Ok(next) => next,
                Err(_) => break,
            };
            let connected = std::mem::replace(&mut server, next_server);
            let handler = on_command.clone();
            if let Ok(permit) = sem.clone().try_acquire_owned() {
                tokio::spawn(handle_windows_client(connected, handler, permit));
            } else {
                tokio::spawn(async move {
                    let mut stream = connected;
                    let _ = tokio::time::timeout(
                        Duration::from_millis(200),
                        stream.write_all(ERR_RESPONSE),
                    )
                    .await;
                });
            }
        }
    }

    pub(super) async fn send_request_async(
        pipe_name: &str,
        payload: &str,
        timeout: Duration,
    ) -> bool {
        let fut = async {
            let mut client = loop {
                match ClientOptions::new().open(pipe_name) {
                    Ok(c) => break c,
                    Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(_) => return false,
                }
            };
            if client.write_all(payload.as_bytes()).await.is_err() {
                return false;
            }
            let _ = client.flush().await;
            let (read_half, _write_half) = tokio::io::split(client);
            let mut reader = BufReader::new(read_half.take(MAX_IPC_LINE_BYTES));
            let mut line = String::new();
            reader.read_line(&mut line).await.is_ok() && parse_ok_response(&line)
        };
        tokio::time::timeout(timeout, fut).await.unwrap_or(false)
    }

    pub(super) fn send_request_to(pipe_name: &str, payload: &str, timeout: Duration) -> bool {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return false;
        };
        rt.block_on(send_request_async(pipe_name, payload, timeout))
    }

    pub(super) fn is_instance_running() -> bool {
        let (pipe_name, _) = default_pipe_name_and_sd();
        send_request_to(&pipe_name, &format_request("ping", None), PING_TIMEOUT)
    }

    pub(super) fn send_command(action: &str, text: Option<&str>) -> bool {
        let (pipe_name, _) = default_pipe_name_and_sd();
        send_request_to(&pipe_name, &format_request(action, text), IO_TIMEOUT)
    }

    pub(super) fn start_server<F>(on_command: F) -> bool
    where
        F: Fn(String, Option<String>) + Send + Sync + 'static,
    {
        let (pipe_name, sd) = default_pipe_name_and_sd();
        let (tx, rx) = mpsc::sync_channel::<bool>(1);
        let handler = Arc::new(on_command);

        let spawned = std::thread::Builder::new()
            .name("hoverdict-ipc".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = tx.send(false);
                    return;
                };
                rt.block_on(async move {
                    let Ok(server) = create_pipe_instance(&pipe_name, true, sd.as_ref()) else {
                        let _ = tx.send(false);
                        return;
                    };
                    // Clean up legacy plaintext loopback port/token file from older versions.
                    let legacy_port = crate::core::config::cache_dir().join("hoverdict-ipc.port");
                    let _ = std::fs::remove_file(legacy_port);
                    let _ = tx.send(true);
                    serve_windows_pipe(server, pipe_name, sd, handler, None).await;
                });
            });

        if spawned.is_err() {
            return false;
        }
        rx.recv().unwrap_or(false)
    }
}

pub fn is_instance_running() -> bool {
    imp::is_instance_running()
}

pub fn send_command(action: &str, text: Option<&str>) -> bool {
    validate_command(action, text).is_ok() && imp::send_command(action, text)
}

pub fn start_server<F>(on_command: F) -> bool
where
    F: Fn(String, Option<String>) + Send + Sync + 'static,
{
    imp::start_server(on_command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    #[test]
    fn dispatch_line_normalization_and_validation() {
        let received = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let rec_c = received.clone();
        let handler = move |act: String, txt: Option<String>| {
            rec_c.lock().unwrap().push((act, txt));
        };

        // Valid command with dash-to-underscore normalization
        assert!(dispatch_line(
            r#"{"action":"show-mini","text":"hello"}"#,
            &handler
        ));
        // Ping is accepted without dispatching a command
        assert!(dispatch_line(r#"{"action":"ping"}"#, &handler));
        #[cfg(target_os = "macos")]
        {
            let pid = std::process::id().to_string();
            assert!(dispatch_line(&format_request("update_probe", Some(&pid)), &handler));
            assert!(!dispatch_line(&format_request("update_probe", Some("0")), &handler));
        }
        // Missing or empty action is rejected
        assert!(!dispatch_line(r#"{"text":"orphan"}"#, &handler));
        assert!(!dispatch_line(r#"{"action":"   "}"#, &handler));
        // Invalid JSON is rejected
        assert!(!dispatch_line("not-json", &handler));
        for bad in [r#"{"action":"typo"}"#, r#"{"action":"query"}"#,
                    r#"{"action":"query","text":"  "}"#, r#"{"action":"query","text":7}"#] {
            assert!(!dispatch_line(bad, &handler));
        }
        assert!(validate_command("query", Some(&"x".repeat(65536))).is_err());
        assert_eq!(dispatch_reply(r#"{"action":"typo"}"#, &handler), UNKNOWN_RESPONSE);
        assert_eq!(dispatch_reply(r#"{"action":"query"}"#, &handler), INVALID_RESPONSE);

        let items = received.lock().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0], ("show_mini".to_string(), Some("hello".to_string())));
    }

    #[test]
    fn parse_ok_response_distinguishes_true_and_false() {
        assert!(parse_ok_response("{\"ok\":true}\n"));
        assert!(!parse_ok_response("{\"ok\":false}\n"));
        assert!(!parse_ok_response("ok"));
        assert!(!parse_ok_response(""));
    }

    #[test]
    fn ipc_server_roundtrip_and_concurrent_non_blocking() {
        let received = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let rec_c = received.clone();
        let handler = Arc::new(move |a: String, t: Option<String>| {
            rec_c.lock().unwrap().push((a, t));
        });

        #[cfg(unix)]
        {
            use std::os::unix::net::{UnixListener, UnixStream};
            use std::sync::atomic::{AtomicBool, Ordering};

            let sock_path = std::env::temp_dir()
                .join(format!("hd_ipc_test_{}.sock", uuid::Uuid::new_v4().simple()));
            let _ = std::fs::remove_file(&sock_path);
            let listener = UnixListener::bind(&sock_path).expect("bind unix test socket");
            let stop = Arc::new(AtomicBool::new(false));
            let stop_srv = stop.clone();
            let srv = std::thread::spawn(move || {
                imp::serve_unix(listener, handler, Some(stop_srv));
            });

            // Open a stalled client that sends nothing (would block a serial server for 2s).
            let _stalled = UnixStream::connect(&sock_path).expect("connect stalled client");

            // A second client must still complete quickly (< 200ms) while the first is stalled.
            let t0 = Instant::now();
            assert!(imp::send_request_to(
                &sock_path,
                &format_request("query", Some("rust")),
                IO_TIMEOUT
            ));
            assert!(
                t0.elapsed() < Duration::from_millis(300),
                "second client was blocked by stalled connection: {:?}",
                t0.elapsed()
            );

            // Invalid JSON must return ok:false (rejected by parse_ok_response).
            assert!(!imp::send_request_to(&sock_path, "not-json\n", IO_TIMEOUT));

            stop.store(true, Ordering::Release);
            let _ = UnixStream::connect(&sock_path);
            srv.join().unwrap();
            let _ = std::fs::remove_file(&sock_path);
        }

        #[cfg(target_os = "windows")]
        {
            use tokio::net::windows::named_pipe::ClientOptions;
            use tokio::sync::oneshot;

            let pipe_name = format!(r"\\.\pipe\hoverdict-test-{}", uuid::Uuid::new_v4().simple());
            let sd = imp::current_user_sid()
                .and_then(|sid| imp::OwnedSecurityDescriptor::for_user_sid(&sid));
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<bool>(1);
            let (stop_tx, stop_rx) = oneshot::channel::<()>();
            let pipe_srv = pipe_name.clone();

            let srv = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let server = imp::create_pipe_instance(&pipe_srv, true, sd.as_ref())
                        .expect("create first test pipe");
                    // Second first_pipe_instance bind on the same name must fail atomically.
                    assert!(imp::create_pipe_instance(&pipe_srv, true, sd.as_ref()).is_err());
                    ready_tx.send(true).unwrap();
                    imp::serve_windows_pipe(server, pipe_srv, sd, handler, Some(stop_rx)).await;
                });
            });
            assert!(ready_rx.recv().unwrap());

            // Open a stalled client that connects and sends nothing.
            let stalled_rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _stalled = stalled_rt.block_on(async {
                ClientOptions::new()
                    .open(&pipe_name)
                    .expect("open stalled pipe client")
            });
            // Brief yield so the server accepts the stalled client and creates the next instance.
            std::thread::sleep(Duration::from_millis(30));

            // A second client must still complete quickly while the first is stalled.
            let t0 = Instant::now();
            assert!(imp::send_request_to(
                &pipe_name,
                &format_request("query", Some("rust")),
                IO_TIMEOUT
            ));
            assert!(
                t0.elapsed() < Duration::from_millis(300),
                "second client was blocked by stalled connection: {:?}",
                t0.elapsed()
            );

            // Invalid JSON must return ok:false.
            assert!(!imp::send_request_to(&pipe_name, "not-json\n", IO_TIMEOUT));

            let _ = stop_tx.send(());
            srv.join().unwrap();
        }

        let items = received.lock().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0], ("query".to_string(), Some("rust".to_string())));
    }
}
