use futures_util::StreamExt;
use serde_json::Value;

use crate::core::config::ServiceConfig;
use crate::core::lang::lang_label;
use crate::core::text::truncate_chars;

use super::{empty_result, TranslationResult};

#[derive(Debug, PartialEq, Eq)]
enum SseEvent {
    Delta(String),
    Error(String),
    Done,
}

/// Byte-level SSE line buffer so multi-byte UTF-8 characters split across TCP
/// chunks are never corrupted into `U+FFFD`.
#[derive(Default)]
struct SseLineParser {
    buf: Vec<u8>,
}

impl SseLineParser {
    fn feed(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let raw_line: Vec<u8> = self.buf.drain(..=pos).collect();
            let line_bytes = &raw_line[..pos];
            let line = String::from_utf8_lossy(line_bytes).trim().to_string();
            if let Some(ev) = Self::parse_line(&line) {
                let is_done = ev == SseEvent::Done;
                events.push(ev);
                if is_done {
                    break;
                }
            }
        }
        events
    }

    fn finish(&mut self) -> Vec<SseEvent> {
        if self.buf.is_empty() {
            return Vec::new();
        }
        let remaining = std::mem::take(&mut self.buf);
        let line = String::from_utf8_lossy(&remaining).trim().to_string();
        Self::parse_line(&line).into_iter().collect()
    }

    fn parse_line(line: &str) -> Option<SseEvent> {
        let data_str = line.strip_prefix("data:")?.trim();
        if data_str == "[DONE]" {
            return Some(SseEvent::Done);
        }
        let obj = serde_json::from_str::<Value>(data_str).ok()?;
        if let Some(err_msg) = extract_error_message(&obj) {
            return Some(SseEvent::Error(err_msg));
        }
        let delta = obj
            .pointer("/choices/0/delta/content")
            .and_then(|v| v.as_str())?;
        if delta.is_empty() {
            None
        } else {
            Some(SseEvent::Delta(delta.to_string()))
        }
    }
}

pub const DEFAULT_SYSTEM_PROMPT: &str = "你是专业翻译助手。请将用户输入精准、自然地翻译为{target_lang}。保留原有段落格式与代码，只输出译文，不要附加任何解释或引号。";

fn ai_mode_prompt(ai_mode: Option<&str>) -> Option<&'static str> {
    match ai_mode.unwrap_or("translate") {
        "polish" => Some("你是专业文字润色专家。请使用{target_lang}对用户输入进行润色，使其表达更自然、地道、清晰流畅，保留原意，只输出润色后的结果。"),
        "grammar" => Some("你是专业语言校对助手。请检查并修正用户输入中的语法、拼写与用词错误，先给出修正后的完整文本，再使用{target_lang}简要列出主要修改点。"),
        "explain" => Some("你是专业词典与语言教师。请使用{target_lang}详细解析用户输入的词句，包括核心释义、常见用法与语境说明，并给出 2 个地道双语例句。"),
        "summarize" => Some("你是专业文本提炼助手。请使用{target_lang}对用户输入进行简明扼要的要点总结，保留核心信息。"),
        _ => None,
    }
}

fn build_system_prompt(custom_prompt: &str, target_name: &str, ai_mode: Option<&str>) -> String {
    if let Some(mode_tpl) = ai_mode_prompt(ai_mode) {
        return mode_tpl.replace("{target_lang}", target_name);
    }
    let trimmed = custom_prompt.trim();
    if trimmed.is_empty() {
        return DEFAULT_SYSTEM_PROMPT.replace("{target_lang}", target_name);
    }
    if trimmed.contains("{target_lang}") {
        trimmed.replace("{target_lang}", target_name)
    } else {
        format!("{trimmed}\n\n目标语言：{target_name}")
    }
}

fn extract_error_message(obj: &Value) -> Option<String> {
    if let Some(msg) = obj.pointer("/error/message").and_then(|v| v.as_str()) {
        if !msg.trim().is_empty() {
            return Some(msg.trim().to_string());
        }
    }
    if let Some(err) = obj.get("error").and_then(|v| v.as_str()) {
        if !err.trim().is_empty() {
            return Some(err.trim().to_string());
        }
    }
    for key in ["message", "msg"] {
        if let Some(m) = obj.get(key).and_then(|v| v.as_str()) {
            if !m.trim().is_empty() && obj.get("choices").is_none() {
                return Some(m.trim().to_string());
            }
        }
    }
    None
}

fn parse_fallback_body(raw_body: &str) -> Result<String, String> {
    let trimmed = raw_body.trim();
    if trimmed.is_empty() {
        return Err("接口返回 200 但无任何译文内容，请检查接口地址、模型或 API Key".into());
    }
    if let Ok(obj) = serde_json::from_str::<Value>(trimmed) {
        if let Some(content) = obj
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
        {
            let t = content.trim();
            if !t.is_empty() {
                return Ok(t.to_string());
            }
        }
        if let Some(err) = extract_error_message(&obj) {
            return Err(format!("接口返回错误: {}", truncate_chars(&err, 180)));
        }
    }
    Err(format!(
        "接口返回 200 但未解析到有效译文：{}",
        truncate_chars(trimmed, 160)
    ))
}

pub async fn translate_stream<F>(
    http: &reqwest::Client,
    query_id: u64,
    service_id: &str,
    service_name: &str,
    icon: &str,
    scfg: &ServiceConfig,
    text: &str,
    _from_lang: &str,
    to_lang: &str,
    ai_mode: Option<&str>,
    on_stream: &F,
) -> TranslationResult
where
    F: Fn(&TranslationResult) + Send + Sync,
{
    let mut res = empty_result(service_id, text, to_lang);
    let endpoint = scfg.endpoint.trim();
    let model = scfg.model.trim();
    if endpoint.is_empty() || model.is_empty() {
        res.error = Some("请先配置接口地址和模型名称".into());
        return res;
    }

    let target_name = lang_label(to_lang);
    let system_prompt = build_system_prompt(&scfg.prompt, target_name, ai_mode);

    let payload = serde_json::json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": text}
        ],
        "temperature": 0.3,
        "stream": true
    });

    let mut req = http
        .post(endpoint)
        .header("Content-Type", "application/json")
        .json(&payload);
    if !scfg.api_key.trim().is_empty() {
        req = req.header("Authorization", format!("Bearer {}", scfg.api_key.trim()));
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            res.error = Some(e.to_string());
            return res;
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        res.error = Some(format!("HTTP {status}: {}", truncate_chars(&body, 200)));
        return res;
    }

    let mut stream = resp.bytes_stream();
    let mut parser = SseLineParser::default();
    let mut acc = String::new();
    let mut raw_sample: Vec<u8> = Vec::new();
    let mut stream_error: Option<String> = None;

    let emit_delta = |acc_text: &str| {
        let partial = TranslationResult {
            query_id,
            service_id: service_id.to_string(),
            service_name: service_name.to_string(),
            icon: icon.to_string(),
            original_text: text.to_string(),
            translated_text: acc_text.to_string(),
            detected_lang: "auto".into(),
            target_lang: to_lang.to_string(),
            phonetics: Vec::new(),
            parts: Vec::new(),
            exchanges: Vec::new(),
            examples: Vec::new(),
            is_streaming: true,
            is_finished: false,
            error: None,
            timing_ms: 0,
        };
        on_stream(&partial);
    };

    'outer: while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                if !acc.is_empty() {
                    res.translated_text = acc.trim().to_string();
                }
                res.error = Some(e.to_string());
                return res;
            }
        };
        if acc.is_empty() && raw_sample.len() < 4096 {
            let take = (4096 - raw_sample.len()).min(bytes.len());
            raw_sample.extend_from_slice(&bytes[..take]);
        }
        for ev in parser.feed(&bytes) {
            match ev {
                SseEvent::Done => break 'outer,
                SseEvent::Error(err) => {
                    stream_error = Some(err);
                    break 'outer;
                }
                SseEvent::Delta(delta) => {
                    acc.push_str(&delta);
                    emit_delta(&acc);
                }
            }
        }
    }

    for ev in parser.finish() {
        match ev {
            SseEvent::Delta(delta) => {
                acc.push_str(&delta);
                emit_delta(&acc);
            }
            SseEvent::Error(err) if stream_error.is_none() => {
                stream_error = Some(err);
            }
            _ => {}
        }
    }

    let trimmed = acc.trim().to_string();
    if !trimmed.is_empty() {
        res.translated_text = trimmed;
        if let Some(err) = stream_error {
            res.error = Some(err);
        }
        return res;
    }

    if let Some(err) = stream_error {
        res.error = Some(format!("接口返回错误: {}", truncate_chars(&err, 180)));
        return res;
    }

    let raw_str = String::from_utf8_lossy(&raw_sample);
    match parse_fallback_body(&raw_str) {
        Ok(text_out) => res.translated_text = text_out,
        Err(err) => res.error = Some(err),
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_parser_handles_split_utf8_cjk_chunks() {
        let payload = "data: {\"choices\":[{\"delta\":{\"content\":\"你好世界\"}}]}\n\ndata: [DONE]\n";
        let bytes = payload.as_bytes();
        // Split right inside the 3-byte UTF-8 sequence of '好'
        let split_idx = payload.find('好').unwrap() + 1;

        let mut parser = SseLineParser::default();
        let ev1 = parser.feed(&bytes[..split_idx]);
        assert!(ev1.is_empty());

        let ev2 = parser.feed(&bytes[split_idx..]);
        assert_eq!(
            ev2,
            vec![SseEvent::Delta("你好世界".into()), SseEvent::Done]
        );
    }

    #[test]
    fn sse_parser_stops_at_done_marker() {
        let payload = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"A\"}}]}\n",
            "data: [DONE]\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"B\"}}]}\n"
        );
        let mut parser = SseLineParser::default();
        let events = parser.feed(payload.as_bytes());
        assert_eq!(events, vec![SseEvent::Delta("A".into()), SseEvent::Done]);
    }

    #[test]
    fn custom_prompt_replaces_placeholder_or_appends_target() {
        assert!(build_system_prompt("", "中文", None).contains("中文"));
        assert_eq!(
            build_system_prompt("Translate to {target_lang} concisely.", "英文", None),
            "Translate to 英文 concisely."
        );
        assert_eq!(
            build_system_prompt("学术风格翻译", "中文", None),
            "学术风格翻译\n\n目标语言：中文"
        );
        assert!(build_system_prompt("", "英文", Some("polish")).contains("润色"));
    }

    #[test]
    fn fallback_body_rejects_empty_or_error_200() {
        assert!(parse_fallback_body("").is_err());
        assert!(parse_fallback_body("<html>404</html>").is_err());
        let err = parse_fallback_body(r#"{"error":{"message":"Invalid API key"}}"#).unwrap_err();
        assert!(err.contains("Invalid API key"));
        let ok = parse_fallback_body(r#"{"choices":[{"message":{"content":"你好"}}]}"#).unwrap();
        assert_eq!(ok, "你好");
    }
}
