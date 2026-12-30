//! Anthropic Claude Messages API translation service (streaming SSE + fallback).

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::core::config::ServiceConfig;
use crate::core::lang::lang_label;
use crate::core::text::is_single_word_query;

use super::{empty_result, sanitize_reqwest_error, TranslationResult};

pub const DEFAULT_ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
pub const DEFAULT_MODEL: &str = "claude-3-5-haiku-latest";

fn build_system_prompt(cfg: &ServiceConfig, text: &str, from_lang: &str, to_lang: &str) -> String {
    let target_name = lang_label(to_lang);
    let source_name = if from_lang == "auto" {
        "源语言"
    } else {
        lang_label(from_lang)
    };
    if !cfg.prompt.trim().is_empty() {
        return cfg
            .prompt
            .replace("{target_lang}", target_name)
            .replace("{source_lang}", source_name);
    }
    if is_single_word_query(text) {
        format!(
            "你是专业词典助手。将用户的单词精准翻译为{target_name}，简洁列出常见词性与释义，无需多余寒暄。"
        )
    } else {
        format!("你是专业翻译引擎。请将用户文本准确、自然地翻译为{target_name}，仅输出译文，不要附加解释。")
    }
}

pub(crate) fn parse_sse_text_delta(line: &str) -> Option<String> {
    let data = line.trim().strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    let val: Value = serde_json::from_str(data).ok()?;
    if val.get("type").and_then(Value::as_str) == Some("content_block_delta") {
        return val
            .pointer("/delta/text")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub async fn translate_stream<F>(
    http: &reqwest::Client,
    query_id: u64,
    service_id: &str,
    service_name: &str,
    icon: &str,
    cfg: &ServiceConfig,
    text: &str,
    from_lang: &str,
    to_lang: &str,
    on_stream: &F,
) -> TranslationResult
where
    F: Fn(&TranslationResult) + Send + Sync,
{
    let mut res = empty_result(service_id, text, to_lang);
    res.query_id = query_id;
    res.service_name = service_name.to_string();
    res.icon = icon.to_string();
    res.detected_lang = from_lang.to_string();

    let api_key = cfg.api_key.trim();
    if api_key.is_empty() {
        res.error = Some("请先配置 Anthropic API Key".into());
        return res;
    }

    let endpoint = if cfg.endpoint.trim().is_empty() {
        DEFAULT_ENDPOINT
    } else {
        cfg.endpoint.trim()
    };
    let model = if cfg.model.trim().is_empty() {
        DEFAULT_MODEL
    } else {
        cfg.model.trim()
    };
    let sys_prompt = build_system_prompt(cfg, text, from_lang, to_lang);

    let body = json!({
        "model": model,
        "max_tokens": 2048,
        "stream": true,
        "system": sys_prompt,
        "messages": [
            { "role": "user", "content": text }
        ]
    });

    let resp = match http
        .post(endpoint)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&body)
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
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&err_body)
            .ok()
            .and_then(|v| v.pointer("/error/message").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| format!("HTTP {status}"));
        res.error = Some(detail);
        return res;
    }

    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !ct.contains("text/event-stream") {
        let raw = resp.text().await.unwrap_or_default();
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(arr) = val.get("content").and_then(Value::as_array) {
                let mut acc = String::new();
                for blk in arr {
                    if let Some(t) = blk.get("text").and_then(Value::as_str) {
                        acc.push_str(t);
                    }
                }
                res.translated_text = acc.trim().to_string();
                return res;
            }
        }
        res.error = Some("Claude 返回格式异常".into());
        return res;
    }

    let mut stream = resp.bytes_stream();
    let mut pending: Vec<u8> = Vec::new();
    let mut acc = String::new();

    while let Some(chunk) = stream.next().await {
        let Ok(bytes) = chunk else {
            break;
        };
        pending.extend_from_slice(&bytes);
        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            if let Some(delta) = parse_sse_text_delta(&line) {
                acc.push_str(&delta);
                res.translated_text = acc.clone();
                res.is_streaming = true;
                res.is_finished = false;
                on_stream(&res);
            }
        }
    }
    if !pending.is_empty() {
        let line = String::from_utf8_lossy(&pending);
        if let Some(delta) = parse_sse_text_delta(&line) {
            acc.push_str(&delta);
        }
    }
    res.translated_text = acc.trim().to_string();
    res.is_streaming = false;
    res.is_finished = true;
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_sse_delta() {
        let line = r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"你好"}}"#;
        assert_eq!(parse_sse_text_delta(line).as_deref(), Some("你好"));
        assert_eq!(
            parse_sse_text_delta(r#"data: {"type":"message_stop"}"#),
            None
        );
    }
}
