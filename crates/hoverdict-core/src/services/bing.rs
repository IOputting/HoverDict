use regex::Regex;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use super::{empty_result, sanitize_reqwest_error, TranslationResult};

pub const HOST_WWW: &str = "www.bing.com";
pub const HOST_CN: &str = "cn.bing.com";

const EDGE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

static IG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"IG:"([A-Za-z0-9]+)""#).unwrap());
static IID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"data-iid="([^"]+)""#).unwrap());
static ABUSE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"params_AbusePreventionHelper\s*=\s*\[(\d+),\s*"([^"]+)",\s*(\d+)\]"#).unwrap()
});

/// Remembers the last Bing host that succeeded in "auto" mode:
/// 0 = unknown, 1 = cn.bing.com, 2 = www.bing.com.
static LAST_OK_HOST: AtomicU8 = AtomicU8::new(0);

/// Normalize user-configured Bing host (`""` / `"auto"` / `"cn.bing.com"` / `"www.bing.com"`).
pub fn normalize_host_pref(endpoint: &str) -> &'static str {
    let lower = endpoint.trim().to_ascii_lowercase();
    if lower.contains("cn.bing.com") {
        HOST_CN
    } else if lower.contains("www.bing.com") {
        HOST_WWW
    } else {
        ""
    }
}

/// Resolve the ordered list of Bing hosts to try for a given `endpoint` preference.
/// - Explicit `"cn.bing.com"` or `"www.bing.com"`: returns only that single host.
/// - Auto (`""`): puts the last known working host first (falling back to `default_first`),
///   followed by the alternate host for automatic failover.
pub fn resolve_hosts(endpoint: &str, default_first: &'static str) -> Vec<&'static str> {
    match normalize_host_pref(endpoint) {
        HOST_CN => vec![HOST_CN],
        HOST_WWW => vec![HOST_WWW],
        _ => {
            let primary = match LAST_OK_HOST.load(Ordering::Relaxed) {
                1 => HOST_CN,
                2 => HOST_WWW,
                _ => default_first,
            };
            let secondary = if primary == HOST_CN { HOST_WWW } else { HOST_CN };
            vec![primary, secondary]
        }
    }
}

/// Record which Bing host succeeded so subsequent "auto" requests try it first.
pub fn note_working_host(host: &str) {
    let code = if host.eq_ignore_ascii_case(HOST_CN) {
        1
    } else if host.eq_ignore_ascii_case(HOST_WWW) {
        2
    } else {
        0
    };
    if code != 0 {
        LAST_OK_HOST.store(code, Ordering::Relaxed);
    }
}

/// Return the appropriate Bing warm-up URL for startup connection pre-warming.
pub fn warm_url(endpoint: &str) -> &'static str {
    match normalize_host_pref(endpoint) {
        HOST_WWW => "https://www.bing.com/dict/search",
        _ => "https://cn.bing.com/dict/search",
    }
}

#[derive(Clone)]
struct BingCreds {
    requested_pref: String,
    host: String,
    ig: String,
    iid: String,
    key: String,
    token: String,
    expires_at: Instant,
}

static CREDS: OnceLock<tokio::sync::Mutex<Option<BingCreds>>> = OnceLock::new();
static SFX: AtomicUsize = AtomicUsize::new(1);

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

/// Background startup pre-warm for Bing translator credentials (`IG`, `key`, `token`) so the
/// first OCR or sentence translation avoids a cold-start HTML fetch stall.
pub async fn prewarm_creds(http: &reqwest::Client, endpoint: &str) {
    let _ = get_creds(http, endpoint, false).await;
}

fn bing_code(code: &str) -> &str {
    match code {
        "auto" | "" => "auto-detect",
        "zh-CN" | "zh" => "zh-Hans",
        "zh-TW" => "zh-Hant",
        other => other,
    }
}

async fn fetch_creds(http: &reqwest::Client, endpoint: &str) -> Result<BingCreds, String> {
    let pref = normalize_host_pref(endpoint);
    let hosts = resolve_hosts(endpoint, HOST_WWW);
    let per_host_timeout = if hosts.len() > 1 {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(12)
    };
    let mut last_err = String::new();
    for host in hosts {
        let resp = match http
            .get(format!("https://{host}/translator"))
            .timeout(per_host_timeout)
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
                last_err = format!("{host}: {}", sanitize_reqwest_error(e));
                continue;
            }
        };
        let resolved_host = resp
            .url()
            .host_str()
            .unwrap_or(host)
            .to_string();
        let html = match tokio::time::timeout(
            per_host_timeout,
            super::read_bounded_text(resp, super::MAX_HTML_BODY_BYTES),
        )
        .await
        {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                last_err = format!("{host}: {e}");
                continue;
            }
            Err(_) => {
                last_err = format!("{host}: 读取响应超时");
                continue;
            }
        };
        if let (Some(ig_c), Some(ab_c)) = (IG_RE.captures(&html), ABUSE_RE.captures(&html)) {
            let iid = IID_RE
                .captures(&html)
                .map(|c| c[1].to_string())
                .unwrap_or_else(|| "translator.5028".into());
            let ttl_ms: u64 = ab_c[3].parse().unwrap_or(600_000);
            let ttl_sec = (ttl_ms / 1000).saturating_sub(30).clamp(120, 1800);
            if pref.is_empty() {
                note_working_host(&resolved_host);
            }
            return Ok(BingCreds {
                requested_pref: pref.to_string(),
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

async fn get_creds(
    http: &reqwest::Client,
    endpoint: &str,
    force: bool,
) -> Result<BingCreds, String> {
    let pref = normalize_host_pref(endpoint);
    let mtx = creds_mutex();
    let mut guard = mtx.lock().await;
    if !force {
        if let Some(ref c) = *guard {
            if Instant::now() < c.expires_at && c.requested_pref == pref {
                return Ok(c.clone());
            }
        }
    }
    let fresh = fetch_creds(http, endpoint).await?;
    *guard = Some(fresh.clone());
    Ok(fresh)
}

pub async fn translate(
    http: &reqwest::Client,
    endpoint: &str,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("bing", text, to_lang);
    let truncated: String = text.chars().take(3000).collect();

    for attempt in 0..2 {
        let creds = match get_creds(http, endpoint, attempt > 0).await {
            Ok(c) => c,
            Err(e) => {
                res.error = Some(e);
                return res;
            }
        };
        let sfx = SFX.fetch_add(1, Ordering::Relaxed);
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
            .timeout(Duration::from_secs(20))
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
                if attempt == 0 {
                    continue;
                }
                res.error = Some(sanitize_reqwest_error(e));
                return res;
            }
        };

        if let Ok(data) = super::read_bounded_json(resp, super::MAX_JSON_BODY_BYTES).await {
            if data.get("statusCode").is_some() && attempt == 0 {
                continue;
            }
            if let Some(txt) = data.pointer("/0/translations/0/text").and_then(|v| v.as_str()) {
                res.translated_text = crate::core::text::decode_html_entities(txt.trim());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_host_pref_handles_variants() {
        assert_eq!(normalize_host_pref(""), "");
        assert_eq!(normalize_host_pref("auto"), "");
        assert_eq!(normalize_host_pref("cn.bing.com"), HOST_CN);
        assert_eq!(normalize_host_pref("https://cn.bing.com/dict/search"), HOST_CN);
        assert_eq!(normalize_host_pref("www.bing.com"), HOST_WWW);
        assert_eq!(normalize_host_pref("HTTPS://WWW.BING.COM"), HOST_WWW);
    }

    #[test]
    fn resolve_hosts_respects_explicit_choice() {
        assert_eq!(resolve_hosts("cn.bing.com", HOST_WWW), vec![HOST_CN]);
        assert_eq!(resolve_hosts("www.bing.com", HOST_CN), vec![HOST_WWW]);
    }

    #[test]
    fn resolve_hosts_auto_includes_both() {
        LAST_OK_HOST.store(0, Ordering::Relaxed);
        assert_eq!(resolve_hosts("", HOST_CN), vec![HOST_CN, HOST_WWW]);
        assert_eq!(resolve_hosts("", HOST_WWW), vec![HOST_WWW, HOST_CN]);
        note_working_host(HOST_WWW);
        assert_eq!(resolve_hosts("", HOST_CN), vec![HOST_WWW, HOST_CN]);
        LAST_OK_HOST.store(0, Ordering::Relaxed);
    }
}
