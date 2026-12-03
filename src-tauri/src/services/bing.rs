use regex::Regex;
use serde_json::Value;
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use super::{empty_result, TranslationResult};

const EDGE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

static IG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"IG:"([A-Za-z0-9]+)""#).unwrap());
static IID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"data-iid="([^"]+)""#).unwrap());
static ABUSE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"params_AbusePreventionHelper\s*=\s*\[(\d+),\s*"([^"]+)",\s*(\d+)\]"#).unwrap()
});

#[derive(Clone)]
struct BingCreds {
    host: String,
    ig: String,
    iid: String,
    key: String,
    token: String,
    expires_at: Instant,
}

static CREDS: OnceLock<tokio::sync::Mutex<Option<BingCreds>>> = OnceLock::new();
static SFX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

fn creds_mutex() -> &'static tokio::sync::Mutex<Option<BingCreds>> {
    CREDS.get_or_init(|| tokio::sync::Mutex::new(None))
}

/// Remove expired Bing credentials from memory (called periodically by janitor).
pub async fn purge_expired_creds() {
    if let Some(mtx) = CREDS.get() {
        let mut guard = mtx.lock().await;
        if let Some(ref c) = *guard {
            if Instant::now() >= c.expires_at {
                *guard = None;
            }
        }
    }
}

fn bing_code(code: &str) -> &str {
    match code {
        "auto" | "" => "auto-detect",
        "zh-CN" | "zh" => "zh-Hans",
        "zh-TW" => "zh-Hant",
        other => other,
    }
}

async fn fetch_creds(http: &reqwest::Client) -> Result<BingCreds, String> {
    let mut last_err = String::new();
    for host in ["www.bing.com", "cn.bing.com"] {
        let resp = match http
            .get(format!("https://{host}/translator"))
            .timeout(Duration::from_secs(20))
            .header("User-Agent", EDGE_UA)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                last_err = format!("{host} HTTP {}", r.status());
                continue;
            }
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let resolved_host = resp
            .url()
            .host_str()
            .unwrap_or(host)
            .to_string();
        let html = resp.text().await.unwrap_or_default();
        if let (Some(ig_c), Some(ab_c)) = (IG_RE.captures(&html), ABUSE_RE.captures(&html)) {
            let iid = IID_RE
                .captures(&html)
                .map(|c| c[1].to_string())
                .unwrap_or_else(|| "translator.5028".into());
            let ttl_ms: u64 = ab_c[3].parse().unwrap_or(600_000);
            let ttl_sec = (ttl_ms / 1000).saturating_sub(30).clamp(120, 1800);
            return Ok(BingCreds {
                host: resolved_host,
                ig: ig_c[1].to_string(),
                iid,
                key: ab_c[1].to_string(),
                token: ab_c[2].to_string(),
                expires_at: Instant::now() + Duration::from_secs(ttl_sec),
            });
        }
        last_err = format!("{host}: failed to parse credentials");
    }
    Err(last_err)
}

async fn get_creds(http: &reqwest::Client, force: bool) -> Result<BingCreds, String> {
    let mtx = creds_mutex();
    let mut guard = mtx.lock().await;
    if !force {
        if let Some(ref c) = *guard {
            if Instant::now() < c.expires_at {
                return Ok(c.clone());
            }
        }
    }
    let fresh = fetch_creds(http).await?;
    *guard = Some(fresh.clone());
    Ok(fresh)
}

pub async fn translate(
    http: &reqwest::Client,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("bing", text, to_lang);
    let truncated: String = text.chars().take(3000).collect();

    for attempt in 0..2 {
        let creds = match get_creds(http, attempt > 0).await {
            Ok(c) => c,
            Err(e) => {
                res.error = Some(e);
                return res;
            }
        };
        let sfx = SFX.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let url = format!(
            "https://{}/ttranslatev3?isVertical=1&IG={}&IID={}&ref=TThis&edgepdftranslator=1&SFX={}",
            creds.host, creds.ig, creds.iid, sfx
        );

        let form = [
            ("fromLang", bing_code(from_lang)),
            ("to", bing_code(to_lang)),
            ("text", truncated.as_str()),
            ("token", creds.token.as_str()),
            ("key", creds.key.as_str()),
            ("tryFetchingGenderDebiasedTranslations", "true"),
        ];

        let resp = match http
            .post(&url)
            .timeout(Duration::from_secs(25))
            .header("User-Agent", EDGE_UA)
            .header("Referer", format!("https://{}/translator", creds.host))
            .header("Origin", format!("https://{}", creds.host))
            .form(&form)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                if attempt == 0 {
                    continue;
                }
                res.error = Some(format!("HTTP {}", r.status()));
                return res;
            }
            Err(e) => {
                res.error = Some(e.to_string());
                return res;
            }
        };

        if let Ok(data) = resp.json::<Value>().await {
            if data.get("statusCode").is_some() && attempt == 0 {
                continue;
            }
            if let Some(txt) = data.pointer("/0/translations/0/text").and_then(|v| v.as_str()) {
                res.translated_text = txt.trim().to_string();
                if let Some(det) = data
                    .pointer("/0/detectedLanguage/language")
                    .and_then(|v| v.as_str())
                {
                    res.detected_lang = det.to_string();
                }
                return res;
            }
        }
    }

    res.error = Some("Bing 翻译失败".into());
    res
}
