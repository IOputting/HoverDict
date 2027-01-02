pub mod baidu;
pub mod bing;
pub mod bing_dict;
pub mod caiyun;
pub mod claude;
pub mod deepl;
pub mod freedict;
pub mod google;
pub mod mymemory;
pub mod openai;
pub mod spell;
pub mod tencent;
pub mod youdao;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use crate::core::cache::{
    TtlCache, TRANSLATION_CACHE_CAP, TRANSLATION_CACHE_MAX_BYTES, TRANSLATION_CACHE_TTL,
};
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
        id: "baidu",
        is_ai: false,
        icon: "app-icon.png",
        description: "百度翻译开放平台 API，密钥请按「AppID:密钥」格式填写（用英文冒号分隔）。",
    },
    ServiceMeta {
        id: "tencent",
        is_ai: false,
        icon: "app-icon.png",
        description: "腾讯云机器翻译（腾讯翻译君），密钥请按「SecretId:SecretKey」格式填写。",
    },
    ServiceMeta {
        id: "caiyun",
        is_ai: false,
        icon: "app-icon.png",
        description: "彩云小译开放平台 API，填入彩云 API Token 即可使用（中/英/日互译）。",
    },
    ServiceMeta {
        id: "claude",
        is_ai: true,
        icon: "icons/CustomOpenAI.png",
        description: "Anthropic Claude 官方 Messages 接口，填入 x-api-key 即可使用（默认 claude-3-5-haiku-latest，支持流式输出）。",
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
    )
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
    if &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    // Reject remote SVG documents to avoid active-content / parser attack surface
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
    /// Display-ready icon reference (e.g. `icons/DeepSeek.png` or `data:image/png;base64,...`).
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
    if crate::core::config::is_local_endpoint(endpoint) {
        return None;
    }
    let host = parsed.host_str()?.to_lowercase();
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
        let Ok(mut resp) = http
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
        // Apply the cap to the decoded body before buffering it in full.
        let mut bytes = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(part)) if part.len() <= 256 * 1024 - bytes.len() => {
                    bytes.extend_from_slice(&part);
                }
                Ok(None) => break,
                _ => {
                    bytes.clear();
                    break;
                }
            }
        }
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

pub(crate) const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_HTML_BODY_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

pub(crate) async fn read_bounded_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err("服务响应体积过大".into());
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(sanitize_reqwest_error)? {
        if chunk.len() > max_bytes.saturating_sub(buf.len()) {
            return Err("服务响应体积过大".into());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub(crate) async fn read_bounded_text(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    let bytes = read_bounded_bytes(resp, max_bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) async fn read_bounded_json(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<serde_json::Value, String> {
    let bytes = read_bounded_bytes(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| "响应 JSON 解析失败".to_string())
}

pub(crate) async fn read_error_snippet(
    mut resp: reqwest::Response,
    max_bytes: usize,
    max_chars: usize,
) -> String {
    let mut buf = Vec::new();
    while let Some(Ok(chunk)) = resp.chunk().await.transpose() {
        let take = chunk.len().min(max_bytes.saturating_sub(buf.len()));
        if take == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= max_bytes {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    crate::core::text::truncate_chars(&text, max_chars)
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
            "claude" | "deepl" | "baidu" | "tencent" | "caiyun"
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

fn service_display_name(cfg: &AppConfig, id: &str) -> String {
    cfg.services
        .get(id)
        .map(|s| s.name.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_string()
}

/// Structured overlay candidate preserving whether a service is permitted to race
/// speculatively in parallel (`allow_concurrent_race == true`) or is primary / fallback-only.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OverlayCandidate {
    pub service_id: String,
    pub allow_concurrent_race: bool,
}

/// Unified candidate plan for in-place OCR / selection overlay.
/// Follows `cfg.routing.overlay` (`primary`, optional `concurrent_services` in user priority
/// order when `concurrent == true`, and `fallback`). Fallback-only services always carry
/// `allow_concurrent_race = false` so they never speculatively race ahead of primary/racing.
pub fn select_overlay_plan(cfg: &AppConfig, is_word: bool) -> Vec<OverlayCandidate> {
    let route = &cfg.routing.overlay;
    let is_dict_only = |id: &str| matches!(id, "bing_dict" | "freedict");
    let is_dict_like = |id: &str| matches!(id, "bing_dict" | "freedict" | "youdao");
    let is_enabled = |id: &str| cfg.services.get(id).map(|s| s.enabled).unwrap_or(false);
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

    let auto_pool = || -> Vec<String> {
        let mut pool = Vec::new();
        let push_pred = |pool: &mut Vec<String>, pred: &dyn Fn(&str) -> bool| {
            for id in &cfg.service_order {
                if !pool.iter().any(|x| x == id) && is_auto(id) && pred(id) {
                    pool.push(id.clone());
                }
            }
        };
        push_pred(&mut pool, &|id| {
            matches_kind(id) && !(if is_word { is_dict_like(id) } else { is_dict_only(id) })
        });
        push_pred(&mut pool, &|id| matches_kind(id) && !is_dict_only(id));
        if pool.is_empty() {
            push_pred(&mut pool, &|id| matches_kind(id));
        }
        if pool.is_empty() {
            push_pred(&mut pool, &|id| !is_dict_only(id));
        }
        if pool.is_empty() {
            push_pred(&mut pool, &|_| true);
        }
        pool
    };
    let pool = auto_pool();

    let mut out: Vec<OverlayCandidate> = Vec::with_capacity(4);
    let push_unique = |out: &mut Vec<OverlayCandidate>, id: &str, allow_concurrent_race: bool| {
        if !out.iter().any(|x| x.service_id == id) {
            out.push(OverlayCandidate {
                service_id: id.to_string(),
                allow_concurrent_race,
            });
        }
    };

    let resolve_overlay_id = |id: &str| -> Option<String> {
        if !is_word && id == "bing_dict" {
            // Users often pick "Bing 词典" for overlay when they want Bing sentence translation.
            // Automatically route sentence queries to Bing 翻译 when enabled.
            if is_enabled("bing") {
                return Some("bing".to_string());
            }
            return None;
        }
        if !is_word && is_dict_only(id) {
            return None;
        }
        if is_enabled(id) {
            Some(id.to_string())
        } else {
            None
        }
    };

    // 1. Primary service (always launched first, never a speculative race add-on)
    if route.primary != "auto" {
        if let Some(resolved) = resolve_overlay_id(&route.primary) {
            push_unique(&mut out, &resolved, false);
        }
    } else if let Some(first) = pool.first() {
        push_unique(&mut out, first, false);
    }

    // 2. Concurrent candidates (only when user enabled concurrent racing)
    if route.concurrent {
        if !route.concurrent_services.is_empty() {
            for id in &route.concurrent_services {
                if let Some(resolved) = resolve_overlay_id(id) {
                    push_unique(&mut out, &resolved, true);
                }
            }
        } else {
            for id in &pool {
                if out.len() >= 3 {
                    break;
                }
                let allow_race = !should_avoid_speculative_hedge(id, cfg);
                push_unique(&mut out, id, allow_race);
            }
        }
    }

    // 3. Fallback-only service (never races speculatively while earlier candidates are in flight)
    match route.fallback.as_str() {
        "none" => {}
        "auto" => {
            if let Some(next) = pool
                .iter()
                .find(|id| !out.iter().any(|x| x.service_id == **id))
            {
                push_unique(&mut out, next, false);
            }
            if out.is_empty() {
                for id in &pool {
                    if out.len() >= 2 {
                        break;
                    }
                    push_unique(&mut out, id, false);
                }
            }
        }
        explicit => {
            if let Some(resolved) = resolve_overlay_id(explicit) {
                push_unique(&mut out, &resolved, false);
            }
        }
    }

    out
}

/// Unified candidate selection for in-place OCR / selection overlay (flat ID list).
pub fn select_overlay_services(cfg: &AppConfig, is_word: bool) -> Vec<String> {
    select_overlay_plan(cfg, is_word)
        .into_iter()
        .map(|c| c.service_id)
        .collect()
}

/// Unified candidate selection for Hover / Selection word lookup card.
/// Follows `cfg.routing.word` (`primary`, `fallback`).
pub fn select_hover_services(cfg: &AppConfig, is_word: bool) -> Result<Vec<String>, &'static str> {
    let route = &cfg.routing.word;
    let primary_id = if route.primary != "auto" {
        route.primary.as_str()
    } else if cfg.hover_service != "auto" {
        cfg.hover_service.as_str()
    } else {
        "auto"
    };

    let mut out: Vec<String> = Vec::with_capacity(2);
    let matches_kind = |id: &str| {
        cfg.services
            .get(id)
            .map(|s| if is_word { s.query_word } else { s.query_sentence })
            .unwrap_or(false)
    };
    let is_enabled = |id: &str| cfg.services.get(id).map(|s| s.enabled).unwrap_or(false);
    let is_auto = |id: &str| {
        cfg.services
            .get(id)
            .map(|s| s.enabled && s.auto_translate)
            .unwrap_or(false)
    };

    if primary_id != "auto" {
        if !is_enabled(primary_id) {
            return Err("指定查词首选服务已禁用，请在设置中重新选择");
        }
        out.push(primary_id.to_string());
    }

    let push_auto_next = |out: &mut Vec<String>, limit: usize| {
        for id in &cfg.service_order {
            if out.len() >= limit {
                break;
            }
            if !out.iter().any(|x| x == id) && is_auto(id) && matches_kind(id) {
                out.push(id.clone());
            }
        }
        for id in &cfg.service_order {
            if out.len() >= limit {
                break;
            }
            if !out.iter().any(|x| x == id) && is_auto(id) {
                out.push(id.clone());
            }
        }
    };

    if out.is_empty() {
        push_auto_next(&mut out, 1);
    }

    match route.fallback.as_str() {
        "none" => {}
        "auto" => {
            if !out.is_empty() {
                push_auto_next(&mut out, 2);
            }
        }
        explicit => {
            if is_enabled(explicit) && !out.iter().any(|x| x == explicit) {
                out.push(explicit.to_string());
            }
        }
    }

    if out.is_empty() {
        let any_enabled = cfg.services.values().any(|s| s.enabled);
        if any_enabled {
            return Err("当前启用服务均已关闭自动翻译，请在设置中开启或指定查词首选服务");
        }
        return Err("请先在设置中启用翻译服务");
    }
    Ok(out)
}

/// Human-readable live summary for Scenario 1 (Word lookup card) in Settings UI.
pub fn describe_word_route(cfg: &AppConfig) -> String {
    match select_hover_services(cfg, true) {
        Ok(list) if !list.is_empty() => {
            let names: Vec<String> = list.iter().map(|id| service_display_name(cfg, id)).collect();
            if names.len() == 1 {
                format!("当前生效：首选 {}（不回退）", names[0])
            } else {
                format!("当前生效：首选 {} → 失败回退 {}", names[0], names[1..].join(" → "))
            }
        }
        Ok(_) => "当前生效：无可用服务，请先启用至少一家翻译服务".into(),
        Err(msg) => format!("当前生效：{msg}"),
    }
}

/// Human-readable live summary for Scenario 2 (Selection / OCR overlay) in Settings UI.
pub fn describe_overlay_route(cfg: &AppConfig) -> String {
    let plan = select_overlay_plan(cfg, false);
    if plan.is_empty() {
        return "当前生效：无可用服务，请先在「服务厂商」中启用并开启自动翻译".into();
    }
    let primary = service_display_name(cfg, &plan[0].service_id);
    if cfg.routing.overlay.concurrent {
        let racing: Vec<String> = plan[1..]
            .iter()
            .filter(|c| c.allow_concurrent_race)
            .map(|c| service_display_name(cfg, &c.service_id))
            .collect();
        let fallback: Vec<String> = plan[1..]
            .iter()
            .filter(|c| !c.allow_concurrent_race)
            .map(|c| service_display_name(cfg, &c.service_id))
            .collect();
        if !racing.is_empty() {
            return if fallback.is_empty() {
                format!("当前生效：首选 {primary} · 并发竞速 [{}]", racing.join(" > "))
            } else {
                format!(
                    "当前生效：首选 {primary} · 并发竞速 [{}] → 失败回退 {}",
                    racing.join(" > "),
                    fallback.join(" → ")
                )
            };
        }
    }
    if plan.len() == 1 {
        format!("当前生效：首选 {primary}（顺序模式，不回退）")
    } else {
        let rest: Vec<String> = plan[1..]
            .iter()
            .map(|c| service_display_name(cfg, &c.service_id))
            .collect();
        format!(
            "当前生效：首选 {primary} → 失败回退 {}（顺序模式）",
            rest.join(" → ")
        )
    }
}

/// Human-readable live summary for Scenario 3 (MiniWindow multi-card) in Settings UI.
pub fn describe_mini_route(cfg: &AppConfig) -> String {
    let mut auto_names = Vec::new();
    let mut manual_names = Vec::new();
    for id in &cfg.service_order {
        if let Some(s) = cfg.services.get(id) {
            if s.enabled {
                if s.auto_translate {
                    auto_names.push(service_display_name(cfg, id));
                } else {
                    manual_names.push(service_display_name(cfg, id));
                }
            }
        }
    }
    if auto_names.is_empty() && manual_names.is_empty() {
        "当前生效：未启用任何翻译服务".into()
    } else if manual_names.is_empty() {
        format!("自动并发：{}", auto_names.join("、"))
    } else if auto_names.is_empty() {
        format!("全部折叠（点击触发）：{}", manual_names.join("、"))
    } else {
        format!(
            "自动并发：{}  |  点击展开：{}",
            auto_names.join("、"),
            manual_names.join("、")
        )
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CachePolicy {
    /// Normal Mini / Hover / single-item lookup: read and write `CacheScope::Full`.
    Full,
    /// Structured/batched overlay queries: never read or write `CacheScope::Full`.
    NoFullCache,
}

pub struct ServiceEngine {
    http: Mutex<reqwest::Client>,
    /// Isolated cache for Mini / Hover / single-item `CacheScope::Full` entries.
    cache: Mutex<TtlCache<CacheKey, TranslationResult>>,
    /// Dedicated cache for `CacheScope::OverlayBatch` and `CacheScope::OverlayContext`
    /// so large OCR pages never evict Mini/Hover dictionary entries.
    overlay_cache: Mutex<TtlCache<CacheKey, TranslationResult>>,
}

fn estimate_cache_entry_bytes(key: &CacheKey, res: &TranslationResult) -> usize {
    let mut bytes = 256
        + key.service_id.len()
        + key.text.len()
        + key.from_lang.len()
        + key.to_lang.len()
        + res.service_id.len()
        + res.service_name.len()
        + res.icon.len()
        + res.original_text.len()
        + res.translated_text.len()
        + res.detected_lang.len()
        + res.target_lang.len();
    for p in &res.phonetics {
        bytes += 32 + p.text.len() + p.accent.len() + p.audio_url.len();
    }
    for part in &res.parts {
        bytes += 24 + part.pos.len();
        for m in &part.means {
            bytes += 24 + m.len();
        }
    }
    for ex in &res.exchanges {
        bytes += 24 + ex.name.len() + ex.value.len();
    }
    for s in &res.examples {
        bytes += 24 + s.source.len() + s.target.len();
    }
    bytes
}

impl ServiceEngine {
    pub fn new(proxy_mode: &str, proxy_url: &str) -> Self {
        let http = build_http_client(proxy_mode, proxy_url);
        Self {
            http: Mutex::new(http),
            cache: Mutex::new(TtlCache::with_max_bytes(
                TRANSLATION_CACHE_TTL,
                TRANSLATION_CACHE_CAP,
                TRANSLATION_CACHE_MAX_BYTES,
            )),
            overlay_cache: Mutex::new(TtlCache::with_max_bytes(
                TRANSLATION_CACHE_TTL,
                TRANSLATION_CACHE_CAP,
                TRANSLATION_CACHE_MAX_BYTES,
            )),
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
        self.overlay_cache.lock_safe().clear();
    }

    pub fn purge_expired_cache(&self) -> usize {
        self.cache.lock_safe().purge_expired() + self.overlay_cache.lock_safe().purge_expired()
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
        self.overlay_cache.lock_safe().get(key).map(|hit| hit.translated_text)
    }

    pub(crate) fn cache_context(&self, key: CacheKey, reply: &str) {
        let mut hit = empty_result(&key.service_id, "", &key.to_lang);
        hit.translated_text = reply.into();
        let bytes = estimate_cache_entry_bytes(&key, &hit);
        self.overlay_cache.lock_safe().insert_weighted(key, hit, bytes);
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
        let full_key = CacheKey {
            scope: CacheScope::Full,
            service_id: service_id.to_string(),
            config_fingerprint: fp,
            text: text.to_string(),
            from_lang: from_lang.to_string(),
            to_lang: to_lang.to_string(),
        };
        self.cache.lock_safe().remove(&full_key);
        let overlay_key = CacheKey {
            scope: CacheScope::OverlayBatch,
            ..full_key
        };
        self.overlay_cache.lock_safe().remove(&overlay_key);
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
        {
            let mut cache = self.cache.lock_safe();
            for service_id in service_ids {
                let scfg = cfg.services.get(service_id).cloned().unwrap_or_default();
                let key = CacheKey {
                    scope: CacheScope::Full,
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
        {
            let mut overlay = self.overlay_cache.lock_safe();
            for service_id in service_ids {
                let scfg = cfg.services.get(service_id).cloned().unwrap_or_default();
                let key = CacheKey {
                    scope: CacheScope::OverlayBatch,
                    service_id: service_id.clone(),
                    config_fingerprint: service_config_fingerprint(&scfg),
                    text: text.to_string(),
                    from_lang: from_lang.to_string(),
                    to_lang: to_lang.to_string(),
                };
                if let Some(hit) = overlay.get(&key) {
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
        // Preserve compact built-in paths. Mini resolves data URIs once per card.
        let icon = if ["local-icon:", "data:"]
            .iter()
            .any(|p| scfg.icon_url.trim_start().starts_with(*p))
        {
            String::new()
        } else {
            resolve_service_icon(service_id, &scfg)
        };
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
        let bytes = estimate_cache_entry_bytes(&key, &res);
        self.overlay_cache.lock_safe().insert_weighted(key, res, bytes);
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
        self.translate_one_with_policy(
            query_id,
            service_id,
            cfg,
            text,
            from_lang,
            to_lang,
            bypass_cache,
            CachePolicy::Full,
            on_stream,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn translate_one_with_policy<F>(
        &self,
        query_id: u64,
        service_id: &str,
        cfg: &AppConfig,
        text: &str,
        from_lang: &str,
        to_lang: &str,
        bypass_cache: bool,
        cache_policy: CachePolicy,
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
        // Preserve compact built-in paths. Mini resolves data URIs once per card.
        let icon = if ["local-icon:", "data:"]
            .iter()
            .any(|p| scfg.icon_url.trim_start().starts_with(*p))
        {
            String::new()
        } else {
            resolve_service_icon(service_id, &scfg)
        };
        let cache_key = CacheKey {
            scope: CacheScope::Full,
            service_id: service_id.to_string(),
            config_fingerprint: service_config_fingerprint(&scfg),
            text: text.to_string(),
            from_lang: from_lang.to_string(),
            to_lang: to_lang.to_string(),
        };

        // Structured/batched overlay queries and internal `{{HD` marker queries must
        // never read or populate the ordinary Full translation cache.
        let use_full_cache = cache_policy == CachePolicy::Full && !text.contains("{{HD");
        if !bypass_cache && use_full_cache {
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
            "baidu" => baidu::translate(&http, &scfg, text, from_lang, to_lang).await,
            "tencent" => tencent::translate(&http, &scfg, text, from_lang, to_lang).await,
            "caiyun" => caiyun::translate(&http, &scfg, text, from_lang, to_lang).await,
            "claude" => {
                claude::translate_stream(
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

        if use_full_cache && res.error.is_none() && (!res.translated_text.is_empty() || !res.parts.is_empty()) {
            let bytes = estimate_cache_entry_bytes(&cache_key, &res);
            self.cache
                .lock_safe()
                .insert_weighted(cache_key, res.clone(), bytes);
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
        cfg.services.insert(
            "custom_openai".into(),
            ServiceConfig {
                enabled: true,
                auto_translate: false,
                query_word: true,
                query_sentence: true,
                builtin: false,
                name: "OpenAI".into(),
                endpoint: "https://api.openai.com/v1/chat/completions".into(),
                model: "gpt-4o-mini".into(),
                ..Default::default()
            },
        );
        cfg.service_order.push("custom_openai".into());

        // Overlay and hover(auto) must NOT auto-call manual-only OpenAI
        assert!(select_overlay_services(&cfg, false).is_empty());
        assert!(select_overlay_services(&cfg, true).is_empty());
        assert!(select_hover_services(&cfg, true).is_err());

        // Mini still lists it (as a collapsed clickable card)
        assert_eq!(select_mini_services(&cfg, false), vec!["custom_openai".to_string()]);

        // Explicit hover_service choice respects user's explicit selection when enabled
        cfg.hover_service = "custom_openai".into();
        assert_eq!(
            select_hover_services(&cfg, true).unwrap(),
            vec!["custom_openai".to_string()]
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
        let mut cfg = AppConfig::default();
        cfg.services.insert(
            "custom_llm".into(),
            ServiceConfig {
                enabled: true,
                builtin: false,
                endpoint: "http://localhost:11434/v1/chat/completions".into(),
                ..Default::default()
            },
        );
        assert!(!should_avoid_speculative_hedge("google", &cfg));
        assert!(!should_avoid_speculative_hedge("youdao", &cfg));
        assert!(should_avoid_speculative_hedge("claude", &cfg));
        assert!(should_avoid_speculative_hedge("deepl", &cfg));
        assert!(should_avoid_speculative_hedge("baidu", &cfg));
        assert!(should_avoid_speculative_hedge("custom_llm", &cfg));
    }

    #[test]
    fn per_scenario_routing_respects_primary_fallback_and_concurrent_order() {
        let mut cfg = AppConfig::default();
        for id in ["bing_dict", "youdao", "bing", "google"] {
            if let Some(s) = cfg.services.get_mut(id) {
                s.enabled = true;
                s.auto_translate = true;
            }
        }

        // Word route: explicit primary + "none" fallback -> single service
        cfg.routing.word.primary = "bing_dict".into();
        cfg.routing.word.fallback = "none".into();
        assert_eq!(select_hover_services(&cfg, true).unwrap(), vec!["bing_dict"]);
        assert!(describe_word_route(&cfg).contains("不回退"));

        // Word route: explicit primary + explicit fallback
        cfg.routing.word.fallback = "youdao".into();
        assert_eq!(
            select_hover_services(&cfg, true).unwrap(),
            vec!["bing_dict", "youdao"]
        );

        // Overlay route: sequential primary -> fallback (concurrent=false by default)
        cfg.routing.overlay.primary = "bing".into();
        cfg.routing.overlay.fallback = "google".into();
        cfg.routing.overlay.concurrent = false;
        assert_eq!(select_overlay_services(&cfg, false), vec!["bing", "google"]);
        assert!(describe_overlay_route(&cfg).contains("顺序模式"));

        // Overlay route: concurrent enabled with explicit priority list
        cfg.routing.overlay.concurrent = true;
        cfg.routing.overlay.concurrent_services = vec!["youdao".into(), "google".into()];
        assert_eq!(
            select_overlay_services(&cfg, false),
            vec!["bing", "youdao", "google"]
        );
        assert!(describe_overlay_route(&cfg).contains("并发竞速"));
        assert!(!describe_mini_route(&cfg).is_empty());
    }

    #[test]
    fn overlay_cache_capacity_is_isolated_from_full_cache() {
        let engine = ServiceEngine::new("none", "");
        let cfg = AppConfig::default();
        let scfg = cfg.services.get("youdao").cloned().unwrap_or_default();
        let key = CacheKey {
            scope: CacheScope::Full,
            service_id: "youdao".into(),
            config_fingerprint: service_config_fingerprint(&scfg),
            text: "important_word".into(),
            from_lang: "en".into(),
            to_lang: "zh-CN".into(),
        };
        let mut full_res = empty_result("youdao", "important_word", "zh-CN");
        full_res.translated_text = "重要词".into();
        engine.cache.lock_safe().insert(key, full_res);

        // Fill overlay cache beyond TRANSLATION_CACHE_CAP; Full cache must remain untouched.
        for i in 0..(TRANSLATION_CACHE_CAP + 40) {
            engine.cache_translation_text(
                "youdao",
                &cfg,
                &format!("overlay_item_{i}"),
                "en",
                "zh-CN",
                &format!("译文_{i}"),
            );
        }
        let hit = engine
            .lookup_cached_full("youdao", &cfg, "important_word", "en", "zh-CN")
            .expect("full cache entry must not be evicted by overlay batch flood");
        assert_eq!(hit.translated_text, "重要词");
    }

    #[test]
    fn overlay_plan_keeps_fallback_service_out_of_concurrent_racing() {
        let mut cfg = AppConfig::default();
        for id in ["google", "bing", "youdao"] {
            if let Some(s) = cfg.services.get_mut(id) {
                s.enabled = true;
                s.auto_translate = true;
            }
        }
        cfg.routing.overlay.primary = "google".into();
        cfg.routing.overlay.concurrent = true;
        cfg.routing.overlay.concurrent_services = vec!["bing".into()];
        cfg.routing.overlay.fallback = "youdao".into();

        let plan = select_overlay_plan(&cfg, false);
        assert_eq!(
            plan,
            vec![
                OverlayCandidate { service_id: "google".into(), allow_concurrent_race: false },
                OverlayCandidate { service_id: "bing".into(), allow_concurrent_race: true },
                OverlayCandidate { service_id: "youdao".into(), allow_concurrent_race: false },
            ]
        );
        let desc = describe_overlay_route(&cfg);
        assert!(desc.contains("并发竞速"));
        assert!(desc.contains("失败回退"));
    }
}
