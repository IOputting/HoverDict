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

pub struct ServiceEngine {
    pub http: reqwest::Client,
    cache: Mutex<TtlCache<CacheKey, TranslationResult>>,
}

impl ServiceEngine {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .read_timeout(std::time::Duration::from_secs(20))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .tcp_nodelay(true)
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
            .expect("reqwest client");
        Self {
            http,
            cache: Mutex::new(TtlCache::new(TRANSLATION_CACHE_TTL, TRANSLATION_CACHE_CAP)),
        }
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

        let t0 = Instant::now();
        let mut res = match service_id {
            "youdao" => youdao::translate(&self.http, text, from_lang, to_lang).await,
            "google" => google::translate(&self.http, text, from_lang, to_lang).await,
            "bing" => bing::translate(&self.http, text, from_lang, to_lang).await,
            "bing_dict" => bing_dict::translate(&self.http, text, from_lang, to_lang).await,
            "freedict" => freedict::translate(&self.http, text, from_lang, to_lang).await,
            "mymemory" => mymemory::translate(&self.http, text, from_lang, to_lang).await,
            "deepl" => deepl::translate(&self.http, &scfg, text, from_lang, to_lang).await,
            _ => {
                if scfg.endpoint.to_lowercase().contains("deepl") {
                    deepl::translate(&self.http, &scfg, text, from_lang, to_lang).await
                } else {
                    openai::translate_stream(
                        &self.http,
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
