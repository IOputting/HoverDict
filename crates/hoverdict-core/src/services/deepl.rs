use serde_json::{json, Value};
use std::time::Duration;

use super::{empty_result, sanitize_reqwest_error, TranslationResult};
use crate::core::config::ServiceConfig;
use crate::core::text::truncate_chars;

fn map_deepl_lang(code: &str, is_target: bool) -> &'static str {
    match code {
        "zh-CN" | "zh" => if is_target { "ZH-HANS" } else { "ZH" },
        "zh-TW" => if is_target { "ZH-HANT" } else { "ZH" },
        "en" => if is_target { "EN-US" } else { "EN" },
        "ja" => "JA",
        "ko" => "KO",
        "fr" => "FR",
        "de" => "DE",
        "es" => "ES",
        "ru" => "RU",
        _ => "EN",
    }
}

/// DeepL Translation API (non-OpenAI standard REST API).
/// Supports official DeepL Free (`:fx` key), DeepL Pro, and self-hosted DeepLX endpoints.
pub async fn translate(
    http: &reqwest::Client,
    scfg: &ServiceConfig,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("deepl", text, to_lang);
    let custom_ep = scfg.endpoint.trim();
    let api_key = scfg.api_key.trim();

    let is_official = custom_ep.is_empty()
        || custom_ep.contains("api-free.deepl.com")
        || custom_ep.contains("api.deepl.com");

    let endpoint = if !custom_ep.is_empty() {
        custom_ep.to_string()
    } else if api_key.ends_with(":fx") {
        "https://api-free.deepl.com/v2/translate".to_string()
    } else {
        "https://api.deepl.com/v2/translate".to_string()
    };

    if is_official && api_key.is_empty() {
        res.error = Some("请先在设置中填写 DeepL Auth Key（或填写自建 DeepLX 接口地址）".into());
        return res;
    }

    let tgt = map_deepl_lang(to_lang, true);
    let req = if is_official {
        let mut body = json!({
            "text": [text],
            "target_lang": tgt,
        });
        if from_lang != "auto" && !from_lang.is_empty() {
            body["source_lang"] = json!(map_deepl_lang(from_lang, false));
        }
        http.post(&endpoint)
            .header("Authorization", format!("DeepL-Auth-Key {api_key}"))
            .json(&body)
    } else {
        // DeepLX compatible payload
        let mut body = json!({
            "text": text,
            "target_lang": tgt,
        });
        if from_lang != "auto" && !from_lang.is_empty() {
            body["source_lang"] = json!(map_deepl_lang(from_lang, false));
        } else {
            body["source_lang"] = json!("auto");
        }
        let r = http.post(&endpoint).json(&body);
        if !api_key.is_empty() {
            r.header("Authorization", format!("Bearer {api_key}"))
        } else {
            r
        }
    };

    // Keep req mutable-free
    let resp = match req.timeout(Duration::from_secs(25)).send().await {
        Ok(r) => r,
        Err(e) => {
            res.error = Some(sanitize_reqwest_error(e));
            return res;
        }
    };
    if !resp.status().is_success() {
        let code = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        let brief = truncate_chars(&err_body, 120);
        res.error = Some(format!("HTTP {code}: {brief}"));
        return res;
    }

    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            res.error = Some(sanitize_reqwest_error(e));
            return res;
        }
    };

    if let Some(t) = data
        .pointer("/translations/0/text")
        .and_then(|v| v.as_str())
    {
        res.translated_text = t.trim().to_string();
    } else if let Some(t) = data.get("data").and_then(|v| v.as_str()) {
        // DeepLX response format
        res.translated_text = t.trim().to_string();
    } else {
        res.error = Some("DeepL 返回格式无法解析".into());
    }
    res
}
