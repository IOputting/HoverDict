//! Cross-platform toggleable TTS playback (Linux, Windows, macOS).
//! Clicking once starts, clicking again stops; new playback kills previous.

use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[cfg(not(target_os = "macos"))]
use super::which;
use crate::core::config::{cache_dir, TtsPolicy};

struct ActivePlayback {
    child: Child,
    key: String,
}

static PLAYER: OnceLock<Mutex<Option<ActivePlayback>>> = OnceLock::new();
static DOWNLOAD_TASK: OnceLock<Mutex<Option<tokio::task::AbortHandle>>> = OnceLock::new();
static PLAY_GEN: AtomicU64 = AtomicU64::new(0);
const MAX_TTS_AUDIO_BYTES: usize = 4 * 1024 * 1024;

fn player_slot() -> &'static Mutex<Option<ActivePlayback>> {
    PLAYER.get_or_init(|| Mutex::new(None))
}

fn download_slot() -> &'static Mutex<Option<tokio::task::AbortHandle>> {
    DOWNLOAD_TASK.get_or_init(|| Mutex::new(None))
}

fn abort_active_download() {
    if let Some(h) = download_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        h.abort();
    }
}

fn replace_active_child(mut child: Child, key: String, expected_gen: u64) {
    let stale_or_prev = {
        let mut guard = player_slot().lock().unwrap_or_else(|e| e.into_inner());
        if PLAY_GEN.load(Ordering::SeqCst) != expected_gen {
            // Cancelled while spawning: kill the newly spawned child outside the lock
            // without disturbing any newer playback.
            Some(ActivePlayback { child, key })
        } else {
            guard.replace(ActivePlayback { child, key })
        }
    };
    if let Some(mut old) = stale_or_prev {
        std::thread::spawn(move || {
            let _ = old.child.kill();
            let _ = old.child.wait();
        });
    }
}

/// Fire-and-forget stop (never blocks the caller, safe to call on UI thread).
/// Returns the new playback generation token.
fn stop_current_async() -> u64 {
    let gen = PLAY_GEN.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    abort_active_download();
    #[cfg(target_os = "windows")]
    win_mci::stop_async();

    let active_opt = {
        let mut guard = player_slot().lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    if let Some(mut active) = active_opt {
        std::thread::spawn(move || {
            let _ = active.child.kill();
            let _ = active.child.wait();
        });
    }
    gen
}

/// Returns `true` if we stopped an active playback matching `same_key`.
/// Caller must have already bumped `PLAY_GEN` synchronously to `expected_gen` so a
/// concurrent newer `speak_start()` is never invalidated by this blocking worker.
fn stop_current(same_key: &str, expected_gen: u64) -> bool {
    if PLAY_GEN.load(Ordering::SeqCst) != expected_gen {
        return true;
    }
    #[cfg(target_os = "windows")]
    let mci_matched = win_mci::stop_if_playing(same_key);
    #[cfg(not(target_os = "windows"))]
    let mci_matched = false;

    let active_opt = {
        let mut guard = player_slot().lock().unwrap_or_else(|e| e.into_inner());
        if PLAY_GEN.load(Ordering::SeqCst) != expected_gen {
            return true;
        }
        guard.take()
    };
    if let Some(mut active) = active_opt {
        let still_running = matches!(active.child.try_wait(), Ok(None));
        let matched = still_running && active.key == same_key;
        std::thread::spawn(move || {
            let _ = active.child.kill();
            let _ = active.child.wait();
        });
        return matched || mci_matched;
    }
    mci_matched
}

#[cfg(target_os = "windows")]
mod win_mci {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, Sender};
    use std::sync::OnceLock;

    #[link(name = "winmm")]
    extern "system" {
        fn mciSendStringW(
            lpsz_command: *const u16,
            lpsz_return: *mut u16,
            cch_return: u32,
            hwnd_callback: isize,
        ) -> u32;
    }

    enum MciReq {
        Play {
            gen: u64,
            path: PathBuf,
            key: String,
            reply: mpsc::SyncSender<bool>,
        },
        Stop {
            same_key: String,
            reply: mpsc::SyncSender<bool>,
        },
        StopAsync,
    }

    fn send_mci(cmd: &str) -> (u32, String) {
        let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ret = [0u16; 128];
        let code = unsafe { mciSendStringW(wide.as_ptr(), ret.as_mut_ptr(), ret.len() as u32, 0) };
        let len = ret.iter().position(|&c| c == 0).unwrap_or(0);
        let text = String::from_utf16_lossy(&ret[..len]).trim().to_lowercase();
        (code, text)
    }

    fn worker() -> &'static Sender<MciReq> {
        static TX: OnceLock<Sender<MciReq>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<MciReq>();
            let _ = std::thread::Builder::new()
                .name("hoverdict-win-mci".into())
                .spawn(move || {
                    let mut current_key = String::new();
                    let mut is_open = false;
                    loop {
                        let req = if is_open {
                            match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                                Ok(r) => r,
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    let (code, mode) = send_mci("status hoverdict_tts mode");
                                    if code != 0 || mode != "playing" {
                                        let _ = send_mci("close hoverdict_tts");
                                        current_key.clear();
                                        is_open = false;
                                    }
                                    continue;
                                }
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        } else {
                            match rx.recv() {
                                Ok(r) => r,
                                Err(_) => break,
                            }
                        };
                        match req {
                            MciReq::Stop { same_key, reply } => {
                                let (code, mode) = send_mci("status hoverdict_tts mode");
                                let playing = code == 0 && mode == "playing";
                                let matched = playing && same_key == current_key;
                                let _ = send_mci("stop hoverdict_tts");
                                let _ = send_mci("close hoverdict_tts");
                                current_key.clear();
                                is_open = false;
                                let _ = reply.send(matched);
                            }
                            MciReq::StopAsync => {
                                let _ = send_mci("stop hoverdict_tts");
                                let _ = send_mci("close hoverdict_tts");
                                current_key.clear();
                                is_open = false;
                            }
                            MciReq::Play { gen, path, key, reply } => {
                                if super::PLAY_GEN.load(super::Ordering::SeqCst) != gen {
                                    let _ = reply.send(false);
                                    continue;
                                }
                                let _ = send_mci("stop hoverdict_tts");
                                let _ = send_mci("close hoverdict_tts");
                                is_open = false;
                                let p = path.to_string_lossy().replace('"', "");
                                let open_cmd =
                                    format!("open \"{p}\" type mpegvideo alias hoverdict_tts");
                                let (c1, _) = send_mci(&open_cmd);
                                let ok = if c1 == 0 {
                                    if super::PLAY_GEN.load(super::Ordering::SeqCst) != gen {
                                        let _ = send_mci("close hoverdict_tts");
                                        false
                                    } else {
                                        let (c2, _) = send_mci("play hoverdict_tts");
                                        if c2 == 0 {
                                            current_key = key;
                                            is_open = true;
                                            true
                                        } else {
                                            let _ = send_mci("close hoverdict_tts");
                                            false
                                        }
                                    }
                                } else {
                                    false
                                };
                                let _ = reply.send(ok);
                            }
                        }
                    }
                });
            tx
        })
    }

    pub fn stop_async() {
        let _ = worker().send(MciReq::StopAsync);
    }

    pub fn stop_if_playing(same_key: &str) -> bool {
        let (reply, rx) = mpsc::sync_channel(1);
        if worker()
            .send(MciReq::Stop {
                same_key: same_key.to_string(),
                reply,
            })
            .is_err()
        {
            return false;
        }
        rx.recv_timeout(std::time::Duration::from_millis(250))
            .unwrap_or(false)
    }

    pub fn play(path: &Path, key: String, gen: u64) -> bool {
        if super::PLAY_GEN.load(super::Ordering::SeqCst) != gen {
            return false;
        }
        let (reply, rx) = mpsc::sync_channel(1);
        if worker()
            .send(MciReq::Play {
                gen,
                path: path.to_path_buf(),
                key,
                reply,
            })
            .is_err()
        {
            return false;
        }
        rx.recv_timeout(std::time::Duration::from_millis(600))
            .unwrap_or(false)
    }
}

fn spawn_audio_player(path: &std::path::Path, key: String, active_gen: u64) -> bool {
    if PLAY_GEN.load(Ordering::SeqCst) != active_gen {
        return true;
    }
    #[cfg(target_os = "windows")]
    if win_mci::play(path, key.clone(), active_gen) {
        return true;
    }
    if PLAY_GEN.load(Ordering::SeqCst) != active_gen {
        return true;
    }

    let child = {
        #[cfg(target_os = "macos")]
        {
            Command::new("afplay")
                .arg(path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        }
        #[cfg(not(target_os = "macos"))]
        {
            if which("mpv") {
                let mut cmd = Command::new("mpv");
                cmd.args(["--no-video", "--really-quiet"])
                    .arg(path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x08000000);
                }
                cmd.spawn().ok()
            } else if which("ffplay") {
                let mut cmd = Command::new("ffplay");
                cmd.args(["-nodisp", "-autoexit", "-loglevel", "quiet"])
                    .arg(path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x08000000);
                }
                cmd.spawn().ok()
            } else if cfg!(target_os = "linux") && which("gst-play-1.0") {
                Command::new("gst-play-1.0")
                    .arg("--quiet")
                    .arg(path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok()
            } else {
                None
            }
        }
    };

    if let Some(c) = child {
        replace_active_child(c, key, active_gen);
        return true;
    }
    false
}

fn spawn_offline_tts(clean: &str, key: String, active_gen: u64) {
    if PLAY_GEN.load(Ordering::SeqCst) != active_gen {
        return;
    }
    let text: String = clean.chars().take(180).collect();
    let child = {
        #[cfg(target_os = "macos")]
        {
            Command::new("say")
                .arg(&text)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            let esc = text.replace('\'', "''");
            let ps = format!(
                "Add-Type -AssemblyName System.Speech; \
                 (New-Object System.Speech.Synthesis.SpeechSynthesizer).Speak('{esc}')"
            );
            Command::new("powershell")
                .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
                .creation_flags(0x08000000)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        }
        #[cfg(target_os = "linux")]
        {
            if which("spd-say") {
                Command::new("spd-say")
                    .arg(&text)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok()
            } else {
                None
            }
        }
    };

    if let Some(c) = child {
        replace_active_child(c, key, active_gen);
    }
}

pub fn stop_speaking() {
    stop_current_async();
}

pub fn speak_start(
    http: reqwest::Client,
    text: String,
    lang: String,
    audio_url: Option<String>,
    policy: TtsPolicy,
) {
    speak_impl(http, text, lang, audio_url, policy, false);
}

pub fn speak_toggle(
    http: reqwest::Client,
    text: String,
    lang: String,
    audio_url: Option<String>,
    policy: TtsPolicy,
) {
    speak_impl(http, text, lang, audio_url, policy, true);
}

fn is_allowed_audio_url(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw) else {
        return false;
    };
    if u.scheme() != "https" {
        return false;
    }
    let Some(host) = u.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    matches!(
        h.as_str(),
        "dict.youdao.com"
            | "translate.googleapis.com"
            | "api.dictionaryapi.dev"
            | "ssl.gstatic.com"
    ) || h.ends_with(".dictionaryapi.dev")
        || h.ends_with(".gstatic.com")
}

fn speak_impl(
    http: reqwest::Client,
    text: String,
    lang: String,
    audio_url: Option<String>,
    policy: TtsPolicy,
    toggle: bool,
) {
    if policy == TtsPolicy::Off {
        return;
    }
    let clean = text.trim().to_string();
    let audio_url = if policy == TtsPolicy::LocalOnly {
        None
    } else {
        audio_url.filter(|u| !u.is_empty() && is_allowed_audio_url(u))
    };
    if clean.is_empty() && audio_url.is_none() {
        return;
    }

    let key = audio_url
        .clone()
        .unwrap_or_else(|| format!("{lang}:{clean}"));

    let active_gen = if !toggle {
        stop_current_async()
    } else {
        abort_active_download();
        PLAY_GEN.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    };

    let handle = crate::runtime::spawn(async move {
        if toggle {
            let k_cmp = key.clone();
            let toggled_off =
                tokio::task::spawn_blocking(move || stop_current(&k_cmp, active_gen))
                    .await
                    .unwrap_or(true);
            if toggled_off || PLAY_GEN.load(Ordering::SeqCst) != active_gen {
                return;
            }
        }

        if policy == TtsPolicy::LocalOnly {
            if PLAY_GEN.load(Ordering::SeqCst) != active_gen {
                return;
            }
            let _ = tokio::task::spawn_blocking(move || {
                spawn_offline_tts(&clean, key, active_gen);
            })
            .await;
            return;
        }

        let url = match audio_url {
            Some(u) => u,
            None => {
                let short: String = clean.chars().take(180).collect();
                let tl = if lang.starts_with("zh") {
                    "zh-CN"
                } else if lang.is_empty() || lang == "auto" {
                    "en"
                } else {
                    lang.as_str()
                };
                let mut u =
                    url::Url::parse("https://translate.googleapis.com/translate_tts").unwrap();
                u.query_pairs_mut()
                    .append_pair("ie", "UTF-8")
                    .append_pair("client", "gtx")
                    .append_pair("tl", tl)
                    .append_pair("q", &short);
                u.to_string()
            }
        };

        let mut h: u64 = 14695981039346656037;
        for b in url.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(1099598103934665603u64 | 1);
        }

        let (tts_dir, target, exists) = tokio::task::spawn_blocking(move || {
            let dir = cache_dir().join("tts");
            let _ = std::fs::create_dir_all(&dir);
            let t = dir.join(format!("{h:016x}.mp3"));
            let ex = t.exists();
            (dir, t, ex)
        })
        .await
        .unwrap_or_else(|_| {
            let dir = cache_dir().join("tts");
            let t = dir.join(format!("{h:016x}.mp3"));
            (dir, t, false)
        });

        if !exists {
            if let Ok(mut resp) = http
                .get(&url)
                .timeout(std::time::Duration::from_secs(20))
                .send()
                .await
            {
                let within_cap = resp
                    .content_length()
                    .is_none_or(|len| len <= MAX_TTS_AUDIO_BYTES as u64);
                if resp.status().is_success() && within_cap {
                    let mut bytes = Vec::new();
                    let mut ok = true;
                    while let Ok(Some(chunk)) = resp.chunk().await {
                        if PLAY_GEN.load(Ordering::SeqCst) != active_gen {
                            ok = false;
                            break;
                        }
                        if chunk.len() > MAX_TTS_AUDIO_BYTES.saturating_sub(bytes.len()) {
                            ok = false;
                            break;
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    if ok && !bytes.is_empty() && PLAY_GEN.load(Ordering::SeqCst) == active_gen {
                        let target_c = target.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            let part = tts_dir.join(format!(
                                "{h:016x}.{}.part",
                                uuid::Uuid::new_v4().simple()
                            ));
                            if std::fs::write(&part, &bytes).is_ok()
                                && std::fs::rename(&part, &target_c).is_err()
                            {
                                let _ = std::fs::remove_file(&part);
                            }
                        })
                        .await;
                    }
                }
            }
        }
        if PLAY_GEN.load(Ordering::SeqCst) != active_gen {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            if PLAY_GEN.load(Ordering::SeqCst) != active_gen {
                return;
            }
            if target.exists() && spawn_audio_player(&target, key.clone(), active_gen) {
                return;
            }
            spawn_offline_tts(&clean, key, active_gen);
        })
        .await;
    });
    if let Some(prev) = download_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(handle.abort_handle())
    {
        prev.abort();
    }
}
