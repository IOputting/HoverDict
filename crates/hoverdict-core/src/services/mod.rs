pub mod bing;
pub mod bing_dict;
pub mod deepl;
pub mod freedict;
pub mod google;
pub mod mymemory;
pub mod openai;
pub mod spell;
pub mod youdao;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use crate::core::cache::{TtlCache, TRANSLATION_CACHE_CAP, TRANSLATION_CACHE_TTL};
use crate::core::config::{config_dir, AppConfig, ServiceConfig};
use crate::core::sync::LockExt;
use crate::core::text::encode_base64;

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
    #[serde(default)]
    pub attempt_id: u64,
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

#[derive(Debug, Clone, Serialize)]
pub struct ServiceMeta {
    pub id: &'static str,
    pub is_ai: bool,
    pub icon: &'static str,
    pub description: &'static str,
}

pub const BUILTIN_CATALOG: &[ServiceMeta] = &[
    ServiceMeta {
        id: "youdao",
        is_ai: false,
        icon: "icons/Youdao.png",
        description: "免费免配置词典与翻译，支持英美音标、多词性释义、词态变化与双语例句。",
    },
    ServiceMeta {
        id: "google",
        is_ai: false,
        icon: "icons/google_web.png",
        description: "免费免配置多语种神经机器翻译。",
    },
    ServiceMeta {
        id: "bing",
        is_ai: false,
        icon: "icons/Bing.png",
        description: "免费免配置微软必应翻译。",
    },
    ServiceMeta {
        id: "bing_dict",
        is_ai: false,
        icon: "icons/Bing.png",
        description: "免费免配置必应词典，提供英美音标、多词性释义、词态变化与双语例句。",
    },
    ServiceMeta {
        id: "freedict",
        is_ai: false,
        icon: "app-icon.png",
        description: "免费免配置英文词典 (dictionaryapi.dev)，提供英英多义项、发音与例句。",
    },
    ServiceMeta {
        id: "mymemory",
        is_ai: false,
        icon: "app-icon.png",
        description: "免费免配置多语种翻译接口 (MyMemory)，适合作为句段补充对照。",
    },
    ServiceMeta {
        id: "deepl",
        is_ai: false,
        icon: "icons/DeepL.png",
        description: "支持 DeepL 官方 Auth Key（:fx 免费 Key 自动走 api-free）或自建 DeepLX 接口地址。",
    },
    ServiceMeta {
        id: "deepseek",
        is_ai: true,
        icon: "icons/DeepSeek.png",
        description: "DeepSeek OpenAI 兼容接口，填入 API Key 即可使用（默认 deepseek-chat，支持流式输出）。",
    },
    ServiceMeta {
        id: "openai",
        is_ai: true,
        icon: "icons/OpenAI.png",
        description: "OpenAI 官方或兼容中转接口，填入 API Key 即可使用（默认 gpt-4o-mini）。",
    },
    ServiceMeta {
        id: "gemini",
        is_ai: true,
        icon: "icons/Gemini.png",
        description: "Google Gemini OpenAI 兼容接口，填入 Gemini API Key 即可使用（默认 gemini-2.0-flash）。",
    },
    ServiceMeta {
        id: "ollama",
        is_ai: true,
        icon: "icons/Ollama.png",
        description: "本地 Ollama 模型服务，无需 API Key，确保本地 Ollama 已启动并拉取对应模型即可。",
    },
];

pub fn builtin_service_catalog() -> Vec<ServiceMeta> {
    BUILTIN_CATALOG.to_vec()
}

const KNOWN_ICONS: &[(&str, &str)] = &[
    ("deepseek", "icons/DeepSeek.png"),
    ("openai", "icons/OpenAI.png"),
    ("gemini", "icons/Gemini.png"),
    ("generativelanguage", "icons/Gemini.png"),
    ("ollama", "icons/Ollama.png"),
    ("11434", "icons/Ollama.png"),
    ("deepl", "icons/DeepL.png"),
];

fn icons_cache_dir() -> std::path::PathBuf {
    let dir = config_dir().join("icons");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn mime_from_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "ico" => "image/x-icon",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => "image/png",
    }
}

fn ext_from_mime(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/x-icon" => "ico",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => "png",
    }
}

static LOCAL_ICON_CACHE: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Convert a stored `icon_url` (including `local-icon:<filename>`) into a WebView-renderable URI.
fn resolve_icon_for_ui(icon_ref: &str) -> String {
    let trimmed = icon_ref.trim();
    if let Some(fname) = trimmed.strip_prefix("local-icon:") {
        // Prevent path traversal
        if !fname.is_empty() && !fname.contains(['/', '\\']) && !fname.contains("..") {
            if let Some(cached) = LOCAL_ICON_CACHE.lock_safe().get(fname).cloned() {
                return cached;
            }
            let path = icons_cache_dir().join(fname);
            if let Ok(bytes) = std::fs::read(&path) {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("png")
                    .to_ascii_lowercase();
                let mime = mime_from_ext(&ext);
                let data_url = format!("data:{mime};base64,{}", encode_base64(&bytes));
                let mut cache = LOCAL_ICON_CACHE.lock_safe();
                if cache.len() >= 64 {
                    cache.clear();
                }
                cache.insert(fname.to_string(), data_url.clone());
                return data_url;
            }
        }
        return "icons/CustomOpenAI.png".into();
    }
    trimmed.to_string()
}

pub fn resolve_service_icon(service_id: &str, cfg: &ServiceConfig) -> String {
    if let Some(meta) = BUILTIN_CATALOG.iter().find(|m| m.id == service_id) {
        return meta.icon.to_string();
    }
    if !cfg.icon_url.is_empty() {
        return resolve_icon_for_ui(&cfg.icon_url);
    }
    let hay = format!("{} {}", cfg.name, cfg.endpoint).to_lowercase();
    for (kw, path) in KNOWN_ICONS {
        if hay.contains(kw) {
            return (*path).to_string();
        }
    }
    "icons/CustomOpenAI.png".into()
}

fn extract_root_domain(host: &str) -> String {
    let parts: Vec<&str> = host.split('.').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 2 {
        return host.to_string();
    }
    // Handle common two-part ccTLDs like co.uk, com.cn, org.cn
    let last2 = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    if matches!(
        last2.as_str(),
        "com.cn" | "net.cn" | "org.cn" | "gov.cn" | "co.uk" | "co.jp" | "com.hk" | "com.tw"
    ) && parts.len() >= 3
    {
        format!("{}.{last2}", parts[parts.len() - 3])
    } else {
        last2
    }
}

fn detect_image_mime(bytes: &[u8], header_ct: &str) -> Option<&'static str> {
    if bytes.len() < 16 || bytes.len() > 256 * 1024 {
        return None;
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) || bytes.starts_with(&[0x00, 0x00, 0x02, 0x00]) {
        return Some("image/x-icon");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    // Reject remote SVG documents to avoid active-content attack surface in WebView
    let ct = header_ct.to_lowercase();
    if ct.starts_with("image/png") {
        return Some("image/png");
    }
    if ct.starts_with("image/x-icon") || ct.starts_with("image/vnd.microsoft.icon") {
        return Some("image/x-icon");
    }
    if ct.starts_with("image/jpeg") {
        return Some("image/jpeg");
    }
    if ct.starts_with("image/webp") {
        return Some("image/webp");
    }
    None
}

#[derive(Debug, Clone, Serialize)]
pub struct FetchedIcon {
    /// Compact value persisted into `config.json` (e.g. `icons/DeepSeek.png` or `local-icon:<file>`).
    pub stored: String,
    /// WebView-ready URI (e.g. `icons/DeepSeek.png` or `data:image/png;base64,...`).
    pub display: String,
}

fn fnv1a_hex(s: &str) -> String {
    let mut h: u64 = 14695981039346656037;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    format!("{h:016x}")
}

/// Automatically resolve or download a service icon, persisting custom favicons to `config_dir()/icons/`.
pub async fn fetch_service_icon(
    http: &reqwest::Client,
    endpoint: &str,
    name: &str,
) -> Option<FetchedIcon> {
    let hay = format!("{name} {endpoint}").to_lowercase();
    for (kw, path) in KNOWN_ICONS {
        if hay.contains(kw) {
            let p = (*path).to_string();
            return Some(FetchedIcon {
                stored: p.clone(),
                display: p,
            });
        }
    }
    let parsed = url::Url::parse(endpoint.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_lowercase();
    let is_private_host = |h: &str| -> bool {
        if h == "localhost" || h.ends_with(".local") || h.ends_with(".internal") {
            return true;
        }
        let stripped = h.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = stripped.parse::<std::net::IpAddr>() {
            return match ip {
                std::net::IpAddr::V4(v4) => {
                    v4.is_loopback()
                        || v4.is_private()
                        || v4.is_link_local()
                        || v4.is_unspecified()
                        || v4.is_broadcast()
                }
                std::net::IpAddr::V6(v6) => {
                    v6.is_loopback()
                        || v6.is_unspecified()
                        || (v6.segments()[0] & 0xfe00) == 0xfc00
                        || (v6.segments()[0] & 0xffc0) == 0xfe80
                }
            };
        }
        false
    };
    if is_private_host(&host) {
        return None;
    }
    let root = extract_root_domain(&host);
    let mut candidates = vec![
        format!("https://{root}/favicon.ico"),
        format!("https://{root}/favicon.png"),
    ];
    if host != root {
        candidates.push(format!("{}://{host}/favicon.ico", parsed.scheme()));
    }
    candidates.push(format!("https://www.google.com/s2/favicons?domain={root}&sz=64"));
    candidates.push(format!("https://icons.duckduckgo.com/ip3/{root}.ico"));

    for url in candidates {
        let Ok(resp) = http
            .get(&url)
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let Ok(bytes) = resp.bytes().await else {
            continue;
        };
        if let Some(mime) = detect_image_mime(&bytes, &ct) {
            let ext = ext_from_mime(mime);
            let fname = format!("{}.{ext}", fnv1a_hex(&root));
            let path = icons_cache_dir().join(&fname);
            let display = format!("data:{mime};base64,{}", encode_base64(&bytes));
            let stored = if std::fs::write(&path, &bytes).is_ok() {
                format!("local-icon:{fname}")
            } else {
                display.clone()
            };
            return Some(FetchedIcon { stored, display });
        }
    }
    None
}

/// Strip URLs (which may contain query text or credentials) from reqwest errors before
/// surfacing them to the UI or writing them to debug logs.
pub(crate) fn sanitize_reqwest_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        return "请求超时".into();
    }
    if e.is_connect() {
        return "连接服务器失败".into();
    }
    if let Some(status) = e.status() {
        return format!("HTTP {status}");
    }
    let clean = e.without_url().to_string();
    if clean.trim().is_empty() {
        "网络请求失败".into()
    } else {
        clean
    }
}

/// Returns true when a service should not be speculatively hedged concurrently on timeout
/// (AI/LLM services, DeepL, custom services, or services with an API key) to avoid
/// duplicate token billing or redundant local LLM inference.
pub fn should_avoid_speculative_hedge(service_id: &str, cfg: &AppConfig) -> bool {
    let Some(scfg) = cfg.services.get(service_id) else {
        return true;
    };
    !scfg.builtin
        || matches!(
            service_id,
            "openai" | "deepseek" | "gemini" | "ollama" | "deepl"
        )
        || !scfg.api_key.trim().is_empty()
}

/// Unified candidate selection for Mini window: enabled services matching word/sentence
/// preference (falling back to all enabled when none match). `auto_translate` is handled
/// by card collapsed state so manual services remain clickable without auto-firing.
pub fn select_mini_services(cfg: &AppConfig, is_word: bool) -> Vec<String> {
    let all_enabled: Vec<String> = cfg
        .service_order
        .iter()
        .filter(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
        .cloned()
        .collect();

    let filtered: Vec<String> = all_enabled
        .iter()
        .filter(|id| {
            cfg.services
                .get(*id)
                .map(|s| if is_word { s.query_word } else { s.query_sentence })
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    if filtered.is_empty() {
        all_enabled
    } else {
        filtered
    }
}

/// Unified candidate selection for in-place OCR / selection overlay.
/// Strictly respects `enabled && auto_translate` (never auto-invokes manual-only services)
/// and prioritizes services matching `is_word` before falling back to other auto services.
pub fn select_overlay_services(cfg: &AppConfig, is_word: bool) -> Vec<String> {
    let is_dict_only = |id: &str| matches!(id, "bing_dict" | "freedict");
    let is_dict_like = |id: &str| matches!(id, "bing_dict" | "freedict" | "youdao");
    let is_auto = |id: &str| {
        cfg.services
            .get(id)
            .map(|s| s.enabled && s.auto_translate)
            .unwrap_or(false)
    };
    let matches_kind = |id: &str| {
        cfg.services
            .get(id)
            .map(|s| if is_word { s.query_word } else { s.query_sentence })
            .unwrap_or(false)
    };

    let mut out: Vec<String> = Vec::with_capacity(3);
    let push_matching = |out: &mut Vec<String>, pred: &dyn Fn(&str) -> bool| {
        for id in &cfg.service_order {
            if out.len() >= 3 {
                break;
            }
            if !out.iter().any(|x| x == id) && is_auto(id) && pred(id) {
                out.push(id.clone());
            }
        }
    };

    // Tier 1: matches word/sentence preference and is non-dict-like (clean concise glosses)
    push_matching(&mut out, &|id| {
        matches_kind(id) && !(if is_word { is_dict_like(id) } else { is_dict_only(id) })
    });
    // Tier 2: matches word/sentence preference and is not dict-only (e.g. Youdao for single words)
    push_matching(&mut out, &|id| matches_kind(id) && !is_dict_only(id));
    // Tier 3: any auto-enabled service matching word/sentence (e.g. bing_dict when it's the only word service)
    if out.is_empty() {
        push_matching(&mut out, &|id| matches_kind(id));
    }
    // Tier 4: if no auto service matches the word/sentence filter (e.g. only Google with default
    // query_word=false enabled), fall back to other auto-enabled non-dict-only services.
    if out.is_empty() {
        push_matching(&mut out, &|id| !is_dict_only(id));
    }
    if out.is_empty() {
        push_matching(&mut out, &|_| true);
    }
    out
}

/// Unified candidate selection for Hover OCR lookup (primary + at most 1 auto-enabled fallback).
/// Never falls back to disabled services or `auto_translate == false` services.
pub fn select_hover_services(cfg: &AppConfig, is_word: bool) -> Result<Vec<String>, &'static str> {
    let mut out: Vec<String> = Vec::with_capacity(2);
    let matches_kind = |id: &str| {
        cfg.services
            .get(id)
            .map(|s| if is_word { s.query_word } else { s.query_sentence })
            .unwrap_or(false)
    };

    if cfg.hover_service != "auto" {
        let enabled = cfg
            .services
            .get(&cfg.hover_service)
            .map(|s| s.enabled)
            .unwrap_or(false);
        if !enabled {
            return Err("指定翻译服务已禁用，请在设置中重新选择");
        }
        out.push(cfg.hover_service.clone());
    }

    // Prefer auto-enabled services matching word/sentence preference first
    for id in &cfg.service_order {
        if out.len() >= 2 {
            break;
        }
        if out.iter().any(|existing| existing == id) {
            continue;
        }
        if cfg
            .services
            .get(id)
            .map(|s| s.enabled && s.auto_translate)
            .unwrap_or(false)
            && matches_kind(id)
        {
            out.push(id.clone());
        }
    }
    // Fill remaining slot with any other auto-enabled service
    for id in &cfg.service_order {
        if out.len() >= 2 {
            break;
        }
        if out.iter().any(|existing| existing == id) {
            continue;
        }
        if cfg
            .services
            .get(id)
            .map(|s| s.enabled && s.auto_translate)
            .unwrap_or(false)
        {
            out.push(id.clone());
        }
    }

    if out.is_empty() {
        let any_enabled = cfg.services.values().any(|s| s.enabled);
        if any_enabled {
            return Err("当前启用服务均已关闭自动翻译，请在设置中开启或指定悬停首选服务");
        }
        return Err("请先在设置中启用翻译服务");
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CacheScope {
    Full,
    OverlayBatch,
    OverlayContext,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CacheKey {
    scope: CacheScope,
    service_id: String,
    config_fingerprint: u64,
    text: String,
    from_lang: String,
    to_lang: String,
}

pub(crate) fn service_config_fingerprint(scfg: &ServiceConfig) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for part in [
        scfg.endpoint.trim(),
        scfg.model.trim(),
        scfg.api_key.trim(),
        scfg.prompt.trim(),
    ] {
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

    pub(crate) fn context_key(
        cfg: &AppConfig, service_id: &str, plan: &str, from: &str, to: &str,
    ) -> CacheKey {
        let fingerprint = cfg.services.get(service_id)
            .map(service_config_fingerprint)
            .unwrap_or_else(|| service_config_fingerprint(&ServiceConfig::default()));
        CacheKey {
            scope: CacheScope::OverlayContext,
            service_id: service_id.into(),
            config_fingerprint: fingerprint,
            text: plan.into(),
            from_lang: from.into(),
            to_lang: to.into(),
        }
    }

    pub(crate) fn cached_context(&self, key: &CacheKey) -> Option<String> {
        self.cache.lock_safe().get(key).map(|hit| hit.translated_text)
    }

    pub(crate) fn cache_context(&self, key: CacheKey, reply: &str) {
        let mut hit = empty_result(&key.service_id, "", &key.to_lang);
        hit.translated_text = reply.into();
        self.cache.lock_safe().insert(key, hit);
    }

    pub fn evict_cache_entry(
        &self,
        service_id: &str,
        cfg: &AppConfig,
        text: &str,
        from_lang: &str,
        to_lang: &str,
    ) {
        let scfg = cfg.services.get(service_id).cloned().unwrap_or_default();
        let fp = service_config_fingerprint(&scfg);
        let mut cache = self.cache.lock_safe();
        for scope in [CacheScope::Full, CacheScope::OverlayBatch] {
            let key = CacheKey {
                scope,
                service_id: service_id.to_string(),
                config_fingerprint: fp,
                text: text.to_string(),
                from_lang: from_lang.to_string(),
                to_lang: to_lang.to_string(),
            };
            cache.remove(&key);
        }
    }

    /// Look up a cached translation across candidate services in order without network I/O.
    /// Checks full dictionary/translation cache first, then overlay batch cache.
    pub fn lookup_cached_any(
        &self,
        service_ids: &[String],
        cfg: &AppConfig,
        text: &str,
        from_lang: &str,
        to_lang: &str,
    ) -> Option<TranslationResult> {
        let mut cache = self.cache.lock_safe();
        for scope in [CacheScope::Full, CacheScope::OverlayBatch] {
            for service_id in service_ids {
                let scfg = cfg.services.get(service_id).cloned().unwrap_or_default();
                let key = CacheKey {
                    scope,
                    service_id: service_id.clone(),
                    config_fingerprint: service_config_fingerprint(&scfg),
                    text: text.to_string(),
                    from_lang: from_lang.to_string(),
                    to_lang: to_lang.to_string(),
                };
                if let Some(hit) = cache.get(&key) {
                    return Some(hit);
                }
            }
        }
        None
    }

    /// Look up a full (non-batch) cached translation for a single service without network I/O.
    pub fn lookup_cached_full(
        &self,
        service_id: &str,
        cfg: &AppConfig,
        text: &str,
        from_lang: &str,
        to_lang: &str,
    ) -> Option<TranslationResult> {
        let scfg = cfg.services.get(service_id).cloned().unwrap_or_default();
        let key = CacheKey {
            scope: CacheScope::Full,
            service_id: service_id.to_string(),
            config_fingerprint: service_config_fingerprint(&scfg),
            text: text.to_string(),
            from_lang: from_lang.to_string(),
            to_lang: to_lang.to_string(),
        };
        self.cache.lock_safe().get(&key)
    }

    /// Store an individual translated item from an overlay batch into the isolated
    /// `OverlayBatch` cache scope so subsequent overlay captures hit cache immediately
    /// without polluting full dictionary lookups in Mini / Hover.
    pub fn cache_translation_text(
        &self,
        service_id: &str,
        cfg: &AppConfig,
        text: &str,
        from_lang: &str,
        to_lang: &str,
        translated: &str,
    ) {
        let trimmed = translated.trim();
        if service_id.is_empty() || trimmed.is_empty() {
            return;
        }
        let scfg = cfg.services.get(service_id).cloned().unwrap_or_default();
        let name = if scfg.name.is_empty() {
            service_id.to_string()
        } else {
            scfg.name.clone()
        };
        let icon = resolve_service_icon(service_id, &scfg);
        let key = CacheKey {
            scope: CacheScope::OverlayBatch,
            service_id: service_id.to_string(),
            config_fingerprint: service_config_fingerprint(&scfg),
            text: text.to_string(),
            from_lang: from_lang.to_string(),
            to_lang: to_lang.to_string(),
        };
        let mut res = empty_result(service_id, text, to_lang);
        res.service_name = name;
        res.icon = icon;
        res.translated_text = trimmed.to_string();
        res.detected_lang = from_lang.to_string();
        self.cache.lock_safe().insert(key, res);
    }

    #[allow(clippy::too_many_arguments)]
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
            scope: CacheScope::Full,
            service_id: service_id.to_string(),
            config_fingerprint: service_config_fingerprint(&scfg),
            text: text.to_string(),
            from_lang: from_lang.to_string(),
            to_lang: to_lang.to_string(),
        };

        // Internal overlay queries contain temporary positional markers.
        // They must never read or populate the ordinary translation cache.
        let temporary = text.contains("{{HD");
        if !bypass_cache && !temporary {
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

        if res.error.is_none() && res.translated_text.trim().is_empty() && res.parts.is_empty() {
            res.error = Some("接口未返回有效翻译结果，请检查配置".into());
        }

        if let Some(ref err) = res.error {
            crate::core::log::warn(
                "translate",
                &format!("service={service_id} ms={} err={err}", res.timing_ms),
            );
        }

        if !temporary && res.error.is_none() && (!res.translated_text.is_empty() || !res.parts.is_empty()) {
            self.cache.lock_safe().insert(cache_key, res.clone());
        }
        res
    }
}

pub fn empty_result(service_id: &str, text: &str, to_lang: &str) -> TranslationResult {
    TranslationResult {
        query_id: 0,
        attempt_id: 0,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_never_auto_invokes_manual_only_services_in_overlay_or_hover_auto() {
        let mut cfg = AppConfig::default();
        for s in cfg.services.values_mut() {
            s.enabled = false;
        }
        if let Some(openai) = cfg.services.get_mut("openai") {
            openai.enabled = true;
            openai.auto_translate = false;
            openai.query_word = true;
            openai.query_sentence = true;
        }

        // Overlay and hover(auto) must NOT auto-call manual-only OpenAI
        assert!(select_overlay_services(&cfg, false).is_empty());
        assert!(select_overlay_services(&cfg, true).is_empty());
        assert!(select_hover_services(&cfg, true).is_err());

        // Mini still lists it (as a collapsed clickable card)
        assert_eq!(select_mini_services(&cfg, false), vec!["openai".to_string()]);

        // Explicit hover_service choice respects user's explicit selection when enabled
        cfg.hover_service = "openai".into();
        assert_eq!(
            select_hover_services(&cfg, true).unwrap(),
            vec!["openai".to_string()]
        );
    }

    #[test]
    fn routing_respects_word_and_sentence_preferences() {
        let mut cfg = AppConfig::default();
        for s in cfg.services.values_mut() {
            s.enabled = false;
        }
        if let Some(yd) = cfg.services.get_mut("youdao") {
            yd.enabled = true;
            yd.auto_translate = true;
            yd.query_word = true;
            yd.query_sentence = false;
        }
        if let Some(gg) = cfg.services.get_mut("google") {
            gg.enabled = true;
            gg.auto_translate = true;
            gg.query_word = false;
            gg.query_sentence = true;
        }

        assert_eq!(select_overlay_services(&cfg, true), vec!["youdao".to_string()]);
        assert_eq!(select_overlay_services(&cfg, false), vec!["google".to_string()]);
        assert_eq!(select_mini_services(&cfg, true), vec!["youdao".to_string()]);
        assert_eq!(select_mini_services(&cfg, false), vec!["google".to_string()]);
    }

    #[test]
    fn context_cache_is_scoped_and_invalidated_with_engine() {
        let cfg = AppConfig::default();
        let engine = ServiceEngine::new("none", "");
        let key = ServiceEngine::context_key(&cfg, "youdao", "plan", "en", "zh");
        engine.cache_context(key.clone(), "设置 {{HD1}}");
        assert_eq!(engine.cached_context(&key).as_deref(), Some("设置 {{HD1}}"));
        assert!(engine.lookup_cached_any(&["youdao".into()], &cfg, "plan", "en", "zh").is_none());
        let other = ServiceEngine::context_key(&cfg, "youdao", "plan", "en", "ja");
        assert!(engine.cached_context(&other).is_none());
        engine.clear_cache();
        assert!(engine.cached_context(&key).is_none());
    }

    #[test]
    fn overlay_batch_cache_does_not_pollute_full_lookup_cache() {
        let engine = ServiceEngine::new("none", "");
        let cfg = AppConfig::default();
        engine.cache_translation_text("youdao", &cfg, "offer", "en", "zh-CN", "报价");

        // Full lookup must miss so Mini/Hover fetches complete phonetics & examples
        assert!(engine
            .lookup_cached_full("youdao", &cfg, "offer", "en", "zh-CN")
            .is_none());

        // Overlay lookup hits the isolated OverlayBatch cache
        let hit = engine
            .lookup_cached_any(&["youdao".to_string()], &cfg, "offer", "en", "zh-CN")
            .expect("overlay cache hit");
        assert_eq!(hit.translated_text, "报价");
    }

    #[test]
    fn metered_hedge_guard_protects_ai_and_deepl_but_allows_free_mt() {
        let cfg = AppConfig::default();
        assert!(!should_avoid_speculative_hedge("google", &cfg));
        assert!(!should_avoid_speculative_hedge("youdao", &cfg));
        assert!(should_avoid_speculative_hedge("openai", &cfg));
        assert!(should_avoid_speculative_hedge("deepseek", &cfg));
        assert!(should_avoid_speculative_hedge("deepl", &cfg));
        assert!(should_avoid_speculative_hedge("ollama", &cfg));
    }
}
