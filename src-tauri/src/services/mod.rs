pub mod bing;
pub mod bing_dict;
pub mod deepl;
pub mod freedict;
pub mod google;
pub mod mymemory;
pub mod openai;
pub mod youdao;

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::Instant;

use crate::core::cache::{TtlCache, TRANSLATION_CACHE_CAP, TRANSLATION_CACHE_TTL};
use crate::core::config::{AppConfig, ServiceConfig};
use crate::core::sync::LockExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Phonetic {
    pub text: String,
    pub accent: String,
    pub audio_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordPart {
    pub pos: String,
    pub means: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordExchange {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExampleSentence {
    pub source: String,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslationResult {
    pub query_id: u64,
    pub service_id: String,
    pub service_name: String,
    pub icon: String,
    pub original_text: String,
    pub translated_text: String,
    pub detected_lang: String,
    pub target_lang: String,
    pub phonetics: Vec<Phonetic>,
    pub parts: Vec<WordPart>,
    #[serde(default)]
    pub exchanges: Vec<WordExchange>,
    #[serde(default)]
    pub examples: Vec<ExampleSentence>,
    pub is_streaming: bool,
    pub is_finished: bool,
    pub error: Option<String>,
    pub timing_ms: u64,
}

const KNOWN_ICONS: &[(&str, &str)] = &[
    ("deepseek", "icons/DeepSeek.png"),
    ("openai", "icons/OpenAI.png"),
    ("gemini", "icons/Gemini.png"),
    ("generativelanguage", "icons/Gemini.png"),
    ("ollama", "icons/Ollama.png"),
    ("11434", "icons/Ollama.png"),
    ("groq", "icons/Groq.png"),
    ("moonshot", "icons/Kimi.png"),
    ("kimi", "icons/Kimi.png"),
    ("bigmodel", "icons/Zhipu.png"),
    ("zhipu", "icons/Zhipu.png"),
    ("openrouter", "icons/OpenRouter.png"),
    ("github", "icons/GitHub.png"),
    ("claude", "icons/claude-code.png"),
    ("anthropic", "icons/claude-code.png"),
    ("deepl", "icons/DeepL.png"),
    ("volc", "icons/Volcano.png"),
    ("doubao", "icons/Doubao.png"),
];

pub fn resolve_service_icon(service_id: &str, cfg: &ServiceConfig) -> String {
    match service_id {
        "youdao" => "icons/Youdao.png".into(),
        "google" => "icons/google_web.png".into(),
        "bing" | "bing_dict" => "icons/Bing.png".into(),
        "deepl" => "icons/DeepL.png".into(),
        "freedict" | "mymemory" => "app-icon.png".into(),
        _ => {
            if !cfg.icon_url.is_empty() {
                return cfg.icon_url.clone();
            }
            let hay = format!("{} {}", cfg.name, cfg.endpoint).to_lowercase();
            for (kw, path) in KNOWN_ICONS {
                if hay.contains(kw) {
                    return (*path).to_string();
                }
            }
            if let Ok(u) = url::Url::parse(&cfg.endpoint) {
                if let Some(host) = u.host_str() {
                    if !host.starts_with("localhost") && !host.starts_with("127.") {
                        return format!("{}://{}/favicon.ico", u.scheme(), host);
                    }
                }
            }
            "icons/CustomOpenAI.png".into()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    service_id: String,
    config_fingerprint: u64,
    text: String,
    from_lang: String,
    to_lang: String,
}

fn service_config_fingerprint(scfg: &ServiceConfig) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for part in [scfg.endpoint.trim(), scfg.model.trim(), scfg.api_key.trim()] {
        for b in part.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(1099511628211);
        }
        h ^= 0xff;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

#[cfg(target_os = "linux")]
fn detect_gnome_system_proxy() -> Option<String> {
    // If standard env vars are already set, let reqwest handle them natively.
    for k in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        if std::env::var(k).map(|v| !v.trim().is_empty()).unwrap_or(false) {
            return None;
        }
    }
    let gget = |schema: &str, key: &str| -> Option<String> {
        let out = std::process::Command::new("gsettings")
            .args(["get", schema, key])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_matches('\'')
                .to_string(),
        )
    };
    if gget("org.gnome.system.proxy", "mode").as_deref() != Some("manual") {
        return None;
    }
    for (sub, scheme) in [("https", "http"), ("http", "http"), ("socks", "socks5")] {
        let schema = format!("org.gnome.system.proxy.{sub}");
        let host = gget(&schema, "host").unwrap_or_default();
        let port: u16 = gget(&schema, "port").and_then(|s| s.parse().ok()).unwrap_or(0);
        if !host.is_empty() && port > 0 {
            return Some(format!("{scheme}://{host}:{port}"));
        }
    }
    None
}

fn normalize_proxy_url(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if s.contains("://") {
        s.to_string()
    } else {
        format!("http://{s}")
    }
}

fn build_http_client(proxy_mode: &str, proxy_url: &str) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .read_timeout(std::time::Duration::from_secs(20))
        .pool_idle_timeout(std::time::Duration::from_secs(30))
        .tcp_keepalive(Some(std::time::Duration::from_secs(30)))
        .tcp_nodelay(true)
        .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36");

    match proxy_mode {
        "none" => {
            builder = builder.no_proxy();
        }
        "custom" => {
            let norm = normalize_proxy_url(proxy_url);
            if !norm.is_empty() {
                if let Ok(p) = reqwest::Proxy::all(&norm) {
                    builder = builder.no_proxy().proxy(p);
                }
            }
        }
        _ => {
            // "system": reqwest's `system-proxy` feature reads Windows WinINet, macOS
            // SystemConfiguration, and env vars; on GNOME Linux also check gsettings.
            #[cfg(target_os = "linux")]
            if let Some(gnome_proxy) = detect_gnome_system_proxy() {
                if let Ok(p) = reqwest::Proxy::all(&gnome_proxy) {
                    builder = builder.proxy(p);
                }
            }
        }
    }

    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

pub struct ServiceEngine {
    http: Mutex<reqwest::Client>,
    cache: Mutex<TtlCache<CacheKey, TranslationResult>>,
}

impl ServiceEngine {
    pub fn new(proxy_mode: &str, proxy_url: &str) -> Self {
        let http = build_http_client(proxy_mode, proxy_url);
        Self {
            http: Mutex::new(http),
            cache: Mutex::new(TtlCache::new(TRANSLATION_CACHE_TTL, TRANSLATION_CACHE_CAP)),
        }
    }

    pub fn http_client(&self) -> reqwest::Client {
        self.http.lock_safe().clone()
    }

    pub fn update_proxy(&self, proxy_mode: &str, proxy_url: &str) {
        let client = build_http_client(proxy_mode, proxy_url);
        *self.http.lock_safe() = client;
    }

    pub fn clear_cache(&self) {
        self.cache.lock_safe().clear();
    }

    pub fn purge_expired_cache(&self) -> usize {
        self.cache.lock_safe().purge_expired()
    }

    pub async fn translate_one<F>(
        &self,
        query_id: u64,
        service_id: &str,
        cfg: &AppConfig,
        text: &str,
        from_lang: &str,
        to_lang: &str,
        bypass_cache: bool,
        on_stream: F,
    ) -> TranslationResult
    where
        F: Fn(&TranslationResult) + Send + Sync,
    {
        let scfg = cfg.services.get(service_id).cloned().unwrap_or_default();
        let name = if scfg.name.is_empty() {
            service_id.to_string()
        } else {
            scfg.name.clone()
        };
        let icon = resolve_service_icon(service_id, &scfg);
        let cache_key = CacheKey {
            service_id: service_id.to_string(),
            config_fingerprint: service_config_fingerprint(&scfg),
            text: text.to_string(),
            from_lang: from_lang.to_string(),
            to_lang: to_lang.to_string(),
        };

        if !bypass_cache {
            if let Some(mut hit) = self.cache.lock_safe().get(&cache_key) {
                hit.query_id = query_id;
                hit.timing_ms = 0;
                return hit;
            }
        }

        let http = self.http_client();
        let t0 = Instant::now();
        let mut res = match service_id {
            "youdao" => youdao::translate(&http, text, from_lang, to_lang).await,
            "google" => google::translate(&http, text, from_lang, to_lang).await,
            "bing" => bing::translate(&http, &scfg.endpoint, text, from_lang, to_lang).await,
            "bing_dict" => bing_dict::translate(&http, &scfg.endpoint, text, from_lang, to_lang).await,
            "freedict" => freedict::translate(&http, text, from_lang, to_lang).await,
            "mymemory" => mymemory::translate(&http, text, from_lang, to_lang).await,
            "deepl" => deepl::translate(&http, &scfg, text, from_lang, to_lang).await,
            _ => {
                if scfg.endpoint.to_lowercase().contains("deepl") {
                    deepl::translate(&http, &scfg, text, from_lang, to_lang).await
                } else {
                    openai::translate_stream(
                        &http,
                        query_id,
                        service_id,
                        &name,
                        &icon,
                        &scfg,
                        text,
                        from_lang,
                        to_lang,
                        &on_stream,
                    )
                    .await
                }
            }
        };

        res.query_id = query_id;
        res.service_id = service_id.to_string();
        res.service_name = name;
        res.icon = icon;
        res.original_text = text.to_string();
        res.target_lang = to_lang.to_string();
        res.timing_ms = t0.elapsed().as_millis() as u64;
        res.is_streaming = false;
        res.is_finished = true;

        if res.error.is_none() && (!res.translated_text.is_empty() || !res.parts.is_empty()) {
            self.cache.lock_safe().insert(cache_key, res.clone());
        }
        res
    }
}

pub fn empty_result(service_id: &str, text: &str, to_lang: &str) -> TranslationResult {
    TranslationResult {
        query_id: 0,
        service_id: service_id.to_string(),
        service_name: String::new(),
        icon: String::new(),
        original_text: text.to_string(),
        translated_text: String::new(),
        detected_lang: "auto".into(),
        target_lang: to_lang.to_string(),
        phonetics: Vec::new(),
        parts: Vec::new(),
        exchanges: Vec::new(),
        examples: Vec::new(),
        is_streaming: false,
        is_finished: true,
        error: None,
        timing_ms: 0,
    }
}
