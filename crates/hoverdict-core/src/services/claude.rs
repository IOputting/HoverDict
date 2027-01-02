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

const MAX_LINE: usize = 256 * 1024;
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_TEXT: usize = 256 * 1024;

async fn bounded_json(mut response: reqwest::Response) -> Result<Value, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(sanitize_reqwest_error)? {
        if chunk.len() > MAX_BODY - bytes.len() {
            return Err("Claude 响应过大".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "Claude 返回格式异常".to_string())
}

fn check_stop(reason: Option<&str>) -> Result<(), &'static str> {
    match reason {
        Some("end_turn" | "stop_sequence") | None => Ok(()),
        Some("max_tokens") => Err("Claude 输出达到长度限制，译文不完整"),
        _ => Err("Claude 未正常结束翻译"),
    }
}

#[derive(Default)]
struct ClaudeStream {
    received: usize,
    line: Vec<u8>,
    text: String,
    complete: bool,
}

impl ClaudeStream {
    fn consume_line(&mut self) -> Result<(), &'static str> {
        let raw = std::str::from_utf8(&self.line).map_err(|_| "Claude 流编码异常")?;
        if let Some(data) = raw.trim().strip_prefix("data:") {
            let val: Value =
                serde_json::from_str(data.trim()).map_err(|_| "Claude 流格式异常")?;
            match val.get("type").and_then(Value::as_str) {
                Some("content_block_delta") => {
                    if let Some(delta) = val.pointer("/delta/text").and_then(Value::as_str) {
                        if delta.len() > MAX_TEXT - self.text.len() {
                            return Err("Claude 译文过长");
                        }
                        self.text.push_str(delta);
                    }
                }
                Some("message_delta") => {
                    check_stop(val.pointer("/delta/stop_reason").and_then(Value::as_str))?;
                }
                Some("message_stop") => self.complete = true,
                Some("error") => return Err("Claude 返回流式错误，译文不完整"),
                _ => {}
            }
        }
        self.line.clear();
        Ok(())
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<(), &'static str> {
        if chunk.len() > MAX_BODY - self.received {
            return Err("Claude 响应过大");
        }
        self.received += chunk.len();
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            if part.len() > MAX_LINE - self.line.len() {
                return Err("Claude 流式响应单行过长");
            }
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                self.consume_line()?;
                if self.complete {
                    break;
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), &'static str> {
        if !self.line.is_empty() {
            self.consume_line()?;
        }
        if !self.complete {
            return Err("Claude 流中断，未收到结束事件");
        }
        Ok(())
    }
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
        .timeout(std::time::Duration::from_secs(90))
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
        let detail = bounded_json(resp)
            .await
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(|s| s.chars().take(180).collect::<String>())
            });
        res.error = Some(match detail {
            Some(msg) if !msg.trim().is_empty() => format!("HTTP {status}: {msg}"),
            _ => format!("HTTP {status}"),
        });
        return res;
    }

    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !ct.contains("text/event-stream") {
        let val = match bounded_json(resp).await {
            Ok(value) => value,
            Err(err) => {
                res.error = Some(err);
                return res;
            }
        };
        if let Err(err) = check_stop(val.get("stop_reason").and_then(Value::as_str)) {
            res.error = Some(err.into());
            return res;
        }
        if let Some(arr) = val.get("content").and_then(Value::as_array) {
            let mut acc = String::new();
            for blk in arr {
                if let Some(t) = blk.get("text").and_then(Value::as_str) {
                    if t.len() > MAX_TEXT - acc.len() {
                        res.error = Some("Claude 译文过长".into());
                        return res;
                    }
                    acc.push_str(t);
                }
            }
            res.translated_text = acc.trim().to_string();
        } else {
            res.error = Some("Claude 返回格式异常".into());
        }
        return res;
    }

    let mut stream = resp.bytes_stream();
    let mut parsed = ClaudeStream::default();
    let mut last_emit: Option<std::time::Instant> = None;
    let mut emitted_len = 0;
    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(part) => part,
            Err(err) => {
                res.error = Some(sanitize_reqwest_error(err));
                break;
            }
        };
        if let Err(err) = parsed.feed(&bytes) {
            res.error = Some(err.into());
            break;
        }
        if parsed.complete {
            break;
        }
        if parsed.text.len() > emitted_len
            && last_emit.is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(50))
        {
            res.translated_text.clone_from(&parsed.text);
            res.is_streaming = true;
            res.is_finished = false;
            on_stream(&res);
            last_emit = Some(std::time::Instant::now());
            emitted_len = parsed.text.len();
        }
    }
    if res.error.is_none() {
        if let Err(err) = parsed.finish() {
            res.error = Some(err.into());
        }
    }
    res.translated_text = parsed.text.trim().to_string();
    res.is_streaming = false;
    res.is_finished = true;
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_sse_delta() {
        let input = "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"你好\"}}\r\n\
                     data: {\"type\":\"message_stop\"}";
        for split in 0..=input.len() {
            let mut s = ClaudeStream::default();
            let (first, second) = input.as_bytes().split_at(split);
            s.feed(first).unwrap();
            s.feed(second).unwrap();
            s.finish().unwrap();
            assert_eq!(s.text, "你好");
        }
    }

    #[test]
    fn claude_rejects_truncated_and_oversized_streams() {
        let mut s = ClaudeStream::default();
        s.feed(b"data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"part\"}}\n")
            .unwrap();
        assert!(s.finish().is_err());
        assert!(s.feed(b"data: {\"type\":\"error\"}\n").is_err());
        assert!(ClaudeStream::default()
            .feed(&vec![b'x'; MAX_LINE + 1])
            .is_err());
        assert!(ClaudeStream::default()
            .feed(b"data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}\n")
            .is_err());
        assert!(ClaudeStream::default()
            .feed(&vec![b'\n'; MAX_BODY + 1])
            .is_err());
    }
}
