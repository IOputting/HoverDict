use serde_json::Value;
use std::time::Duration;

use super::{empty_result, sanitize_reqwest_error, TranslationResult};
use crate::core::lang::detect_language;

fn map_mymemory_lang(code: &str) -> &'static str {
    match code {
        "zh-CN" | "zh" => "zh-CN",
        "zh-TW" => "zh-TW",
        "en" => "en",
        "ja" => "ja",
        "ko" => "ko",
        "fr" => "fr",
        "de" => "de",
        "es" => "es",
        "ru" => "ru",
        _ => "en",
    }
}

/// MyMemory Free Translation API (https://mymemory.translated.net/) — free, no API key required.
pub async fn translate(
    http: &reqwest::Client,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("mymemory", text, to_lang);
    let src = if from_lang == "auto" || from_lang.is_empty() {
        detect_language(text)
    } else {
        from_lang
    };
    let pair = format!("{}|{}", map_mymemory_lang(src), map_mymemory_lang(to_lang));

    let resp = match http
        .get("https://api.mymemory.translated.net/get")
        .timeout(Duration::from_secs(25))
        .query(&[("q", text), ("langpair", pair.as_str())])
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            res.error = Some(sanitize_reqwest_error(e));
            return res;
        }
    };
    if !resp.status().is_success() {
        res.error = Some(format!("HTTP {}", resp.status()));
        return res;
    }

    let data: Value = match super::read_bounded_json(resp, super::MAX_JSON_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => {
            res.error = Some(e);
            return res;
        }
    };

    if let Some(status) = data.get("responseStatus").and_then(|v| v.as_u64()) {
        if status != 200 {
            let msg = data
                .get("responseDetails")
                .and_then(|v| v.as_str())
                .unwrap_or("MyMemory 翻译失败");
            res.error = Some(msg.to_string());
            return res;
        }
    }

    if let Some(t) = data
        .pointer("/responseData/translatedText")
        .and_then(|v| v.as_str())
    {
        res.translated_text = t.trim().to_string();
    } else {
        res.error = Some("MyMemory 返回为空".into());
    }
    res
}
