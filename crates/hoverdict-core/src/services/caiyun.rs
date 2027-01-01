//! Caiyun Xiaoyi (彩云小译) translation service.

use serde_json::{json, Value};

use crate::core::config::ServiceConfig;

use super::{empty_result, sanitize_reqwest_error, TranslationResult};

pub const DEFAULT_ENDPOINT: &str = "https://api.interpreter.caiyunai.com/v1/translator";

fn map_lang(code: &str) -> &'static str {
    match code {
        "zh-CN" | "zh-TW" | "zh" => "zh",
        "en" => "en",
        "ja" => "ja",
        _ => "auto",
    }
}

pub(crate) fn trans_type(from_lang: &str, to_lang: &str) -> String {
    let from = map_lang(from_lang);
    let to = match map_lang(to_lang) {
        "auto" => "zh",
        other => other,
    };
    format!("{from}2{to}")
}

pub async fn translate(
    http: &reqwest::Client,
    cfg: &ServiceConfig,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("caiyun", text, to_lang);
    let token = cfg.api_key.trim();
    if token.is_empty() {
        res.error = Some("请先配置彩云小译 API Token".into());
        return res;
    }

    let endpoint = if cfg.endpoint.trim().is_empty() {
        DEFAULT_ENDPOINT
    } else {
        cfg.endpoint.trim()
    };

    let lines: Vec<&str> = text.lines().collect();
    let payload = json!({
        "source": if lines.is_empty() { vec![text] } else { lines },
        "trans_type": trans_type(from_lang, to_lang),
        "request_id": uuid::Uuid::new_v4().simple().to_string(),
        "detect": from_lang == "auto",
    });

    let resp = match http
        .post(endpoint)
        .header("content-type", "application/json")
        .header("x-authorization", format!("token {token}"))
        .json(&payload)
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

    let val: Value = match super::read_bounded_json(resp, super::MAX_JSON_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => {
            res.error = Some(format!("解析彩云返回失败: {e}"));
            return res;
        }
    };

    if let Some(arr) = val.get("target").and_then(Value::as_array) {
        let out: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        res.translated_text = out.join("\n").trim().to_string();
    } else if let Some(msg) = val.get("message").and_then(Value::as_str) {
        res.error = Some(msg.to_string());
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_caiyun_trans_type() {
        assert_eq!(trans_type("auto", "zh-CN"), "auto2zh");
        assert_eq!(trans_type("zh-CN", "en"), "zh2en");
        assert_eq!(trans_type("en", "ja"), "en2ja");
    }
}
