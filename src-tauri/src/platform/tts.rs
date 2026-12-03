//! Cross-platform toggleable TTS playback (Linux, Windows, macOS).
//! Clicking once starts, clicking again stops; new playback kills previous.

use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};

#[cfg(not(target_os = "macos"))]
use super::which;
use crate::core::config::cache_dir;

struct ActivePlayback {
    child: Child,
    key: String,
}

static PLAYER: OnceLock<Mutex<Option<ActivePlayback>>> = OnceLock::new();

fn player_slot() -> &'static Mutex<Option<ActivePlayback>> {
    PLAYER.get_or_init(|| Mutex::new(None))
}

/// Returns true if we stopped an active playback matching `same_key` (toggle-off).
/// Never blocks the caller waiting for child process termination.
fn stop_current(same_key: Option<&str>) -> bool {
    let active_opt = {
        let mut guard = player_slot().lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    if let Some(mut active) = active_opt {
        let still_running = matches!(active.child.try_wait(), Ok(None));
        let matched = still_running && same_key.map(|k| active.key == k).unwrap_or(false);
        std::thread::spawn(move || {
            let _ = active.child.kill();
            let _ = active.child.wait();
        });
        return matched;
    }
    false
}

fn spawn_audio_player(path: &std::path::Path, key: String) -> bool {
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
            } else {
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    let p = path.to_string_lossy().replace('\'', "''");
                    let ps = format!(
                        "Add-Type -AssemblyName presentationCore; \
                         $m = New-Object System.Windows.Media.MediaPlayer; \
                         $m.Open([Uri]'{p}'); $m.Play(); \
                         for ($i = 0; $i -lt 30 -and -not $m.NaturalDuration.HasTimeSpan; $i++) {{ Start-Sleep -Milliseconds 100 }}; \
                         if ($m.NaturalDuration.HasTimeSpan) {{ \
                           while ($m.Position -lt $m.NaturalDuration.TimeSpan) {{ Start-Sleep -Milliseconds 100 }} \
                         }} else {{ Start-Sleep -Milliseconds 1500 }}; \
                         $m.Close()"
                    );
                    Command::new("powershell")
                        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
                        .creation_flags(0x08000000)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .ok()
                }
                #[cfg(not(target_os = "windows"))]
                {
                    None
                }
            }
        }
    };

    if let Some(c) = child {
        let mut guard = player_slot().lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ActivePlayback { child: c, key });
        return true;
    }
    false
}

fn spawn_offline_tts(clean: &str, key: String) {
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
        let mut guard = player_slot().lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ActivePlayback { child: c, key });
    }
}

pub fn stop_speaking() {
    let _ = stop_current(None);
}

pub fn speak_start(http: reqwest::Client, text: String, lang: String, audio_url: Option<String>) {
    speak_impl(http, text, lang, audio_url, false);
}

pub fn speak_toggle(http: reqwest::Client, text: String, lang: String, audio_url: Option<String>) {
    speak_impl(http, text, lang, audio_url, true);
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
    toggle: bool,
) {
    let clean = text.trim().to_string();
    let audio_url = audio_url.filter(|u| !u.is_empty() && is_allowed_audio_url(u));
    if clean.is_empty() && audio_url.is_none() {
        return;
    }

    let key = audio_url
        .clone()
        .unwrap_or_else(|| format!("{lang}:{clean}"));

    if stop_current(if toggle { Some(&key) } else { None }) && toggle {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let tts_dir = cache_dir().join("tts");
        let _ = std::fs::create_dir_all(&tts_dir);

        let url = match audio_url.filter(|u| !u.is_empty()) {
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
        let target = tts_dir.join(format!("{h:016x}.mp3"));

        if !target.exists() {
            if let Ok(resp) = http
                .get(&url)
                .timeout(std::time::Duration::from_secs(20))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes().await {
                        if !bytes.is_empty() {
                            let part = tts_dir.join(format!(
                                "{h:016x}.{}.part",
                                uuid::Uuid::new_v4().simple()
                            ));
                            if std::fs::write(&part, &bytes).is_ok() {
                                if std::fs::rename(&part, &target).is_err() {
                                    let _ = std::fs::remove_file(&part);
                                }
                            }
                        }
                    }
                }
            }
        }
        if target.exists() && spawn_audio_player(&target, key.clone()) {
            return;
        }
        spawn_offline_tts(&clean, key);
    });
}
