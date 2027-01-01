use futures_util::StreamExt;
use serde_json::Value;

use crate::core::config::ServiceConfig;
use crate::core::lang::lang_label;
use crate::core::text::truncate_chars;

use super::{
    empty_result, read_error_snippet, sanitize_reqwest_error, TranslationResult,
    MAX_ERROR_BODY_BYTES,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinishReason {
    Stop,
    Length,
}

#[derive(Debug, PartialEq, Eq)]
enum SseEvent {
    Delta(String),
    Finish(FinishReason),
    Error(String),
    Done,
}

/// Byte-level SSE line buffer so multi-byte UTF-8 characters split across TCP
/// chunks are never corrupted into `U+FFFD`.
#[derive(Default)]
struct SseLineParser {
    buf: Vec<u8>,
}

const MAX_SSE_LINE_BYTES: usize = 256 * 1024;
const MAX_FALLBACK_BODY_BYTES: usize = 512 * 1024;
const MAX_STREAM_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_STREAM_TEXT_BYTES: usize = 256 * 1024;

impl SseLineParser {
    fn feed(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            if part.len() > MAX_SSE_LINE_BYTES.saturating_sub(self.buf.len()) {
                self.buf.clear();
                events.push(SseEvent::Error("流式响应单行过长".into()));
                return events;
            }
            self.buf.extend_from_slice(part);
            if self.buf.ends_with(b"\n") {
                let raw_line = std::mem::take(&mut self.buf);
                let line = String::from_utf8_lossy(&raw_line).trim().to_string();
                let parsed = Self::parse_line(&line);
                let mut hit_done = false;
                for ev in parsed {
                    if ev == SseEvent::Done {
                        hit_done = true;
                    }
                    events.push(ev);
                    if hit_done {
                        break;
                    }
                }
                if hit_done {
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
        Self::parse_line(&line)
    }

    fn parse_line(line: &str) -> Vec<SseEvent> {
        let Some(data_str) = line.strip_prefix("data:").map(str::trim) else {
            return Vec::new();
        };
        if data_str == "[DONE]" {
            return vec![SseEvent::Done];
        }
        let Ok(obj) = serde_json::from_str::<Value>(data_str) else {
            return Vec::new();
        };
        if let Some(err_msg) = extract_error_message(&obj) {
            return vec![SseEvent::Error(err_msg)];
        }
        let mut out = Vec::with_capacity(2);
        if let Some(delta) = obj
            .pointer("/choices/0/delta/content")
            .and_then(|v| v.as_str())
        {
            if !delta.is_empty() {
                out.push(SseEvent::Delta(delta.to_string()));
            }
        }
        if let Some(reason) = obj
            .pointer("/choices/0/finish_reason")
            .and_then(|v| v.as_str())
        {
            match reason.trim().to_ascii_lowercase().as_str() {
                "" => {}
                "length" | "max_tokens" => out.push(SseEvent::Finish(FinishReason::Length)),
                "content_filter" => out.push(SseEvent::Error("内容被模型安全策略过滤".into())),
                _ => out.push(SseEvent::Finish(FinishReason::Stop)),
            }
        }
        out
    }
}

pub const DEFAULT_SYSTEM_PROMPT: &str = "你是专业翻译助手。请将用户输入精准、自然地翻译为{target_lang}。保留原有段落格式与代码，只输出译文，不要附加任何解释或引号。";
pub const DEFAULT_SYSTEM_PROMPT_WITH_SOURCE: &str = "你是专业翻译助手。请将用户的{source_lang}输入精准、自然地翻译为{target_lang}。保留原有段落格式与代码，只输出译文，不要附加任何解释或引号。";

fn build_system_prompt(custom_prompt: &str, from_lang: &str, target_name: &str) -> String {
    let explicit_source = !from_lang.trim().is_empty() && from_lang.trim() != "auto";
    let source_name = if explicit_source {
        lang_label(from_lang.trim())
    } else {
        "原文"
    };
    let trimmed = custom_prompt.trim();
    if trimmed.is_empty() {
        return if explicit_source {
            DEFAULT_SYSTEM_PROMPT_WITH_SOURCE
                .replace("{source_lang}", source_name)
                .replace("{target_lang}", target_name)
        } else {
            DEFAULT_SYSTEM_PROMPT.replace("{target_lang}", target_name)
        };
    }
    let has_target = trimmed.contains("{target_lang}");
    let has_source = trimmed.contains("{source_lang}");
    let mut out = trimmed
        .replace("{target_lang}", target_name)
        .replace("{source_lang}", source_name);
    let mut extra = Vec::new();
    if explicit_source && !has_source {
        extra.push(format!("源语言：{source_name}"));
    }
    if !has_target {
        extra.push(format!("目标语言：{target_name}"));
    }
    if !extra.is_empty() {
        out.push_str("\n\n");
        out.push_str(&extra.join("；"));
    }
    out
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

#[allow(clippy::too_many_arguments)]
pub async fn translate_stream<F>(
    http: &reqwest::Client,
    query_id: u64,
    service_id: &str,
    service_name: &str,
    icon: &str,
    scfg: &ServiceConfig,
    text: &str,
    from_lang: &str,
    to_lang: &str,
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
    let system_prompt = build_system_prompt(&scfg.prompt, from_lang, target_name);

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
        .timeout(std::time::Duration::from_secs(90))
        .header("Content-Type", "application/json")
        .json(&payload);
    if !scfg.api_key.trim().is_empty() {
        req = req.header("Authorization", format!("Bearer {}", scfg.api_key.trim()));
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            res.error = Some(sanitize_reqwest_error(e));
            return res;
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body = read_error_snippet(resp, MAX_ERROR_BODY_BYTES, 200).await;
        res.error = Some(format!("HTTP {status}: {body}"));
        return res;
    }

    let mut stream = resp.bytes_stream();
    let mut parser = SseLineParser::default();
    let mut acc = String::new();
    let mut total_bytes: usize = 0;
    let mut raw_sample: Vec<u8> = Vec::new();
    let mut stream_error: Option<String> = None;

    let emit_delta = |acc_text: &str| {
        let partial = TranslationResult {
            query_id,
            attempt_id: 0,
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

    let mut saw_done = false;
    let mut saw_sse_event = false;
    let mut finish_reason: Option<FinishReason> = None;
    let mut last_emit = std::time::Instant::now() - std::time::Duration::from_millis(100);
    'outer: while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                if !acc.is_empty() {
                    res.translated_text = acc.trim().to_string();
                }
                res.error = Some(sanitize_reqwest_error(e));
                return res;
            }
        };
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_STREAM_BODY_BYTES {
            stream_error = Some("流式响应体积过大，已中止接收".into());
            break 'outer;
        }
        if acc.is_empty() && !saw_sse_event && raw_sample.len() < MAX_FALLBACK_BODY_BYTES {
            let take = (MAX_FALLBACK_BODY_BYTES - raw_sample.len()).min(bytes.len());
            raw_sample.extend_from_slice(&bytes[..take]);
        }
        let mut got_delta = false;
        for ev in parser.feed(&bytes) {
            saw_sse_event = true;
            match ev {
                SseEvent::Done => {
                    saw_done = true;
                    break 'outer;
                }
                SseEvent::Finish(reason) => {
                    finish_reason = Some(reason);
                }
                SseEvent::Error(err) => {
                    stream_error = Some(err);
                    break 'outer;
                }
                SseEvent::Delta(delta) => {
                    if acc.len().saturating_add(delta.len()) > MAX_STREAM_TEXT_BYTES {
                        stream_error = Some("流式译文超出长度上限，已中止接收".into());
                        break 'outer;
                    }
                    acc.push_str(&delta);
                    got_delta = true;
                }
            }
        }
        if got_delta && last_emit.elapsed() >= std::time::Duration::from_millis(50) {
            emit_delta(&acc);
            last_emit = std::time::Instant::now();
        }
    }

    if !saw_done && stream_error.is_none() {
        for ev in parser.finish() {
            match ev {
                SseEvent::Delta(delta) => {
                    if acc.len().saturating_add(delta.len()) > MAX_STREAM_TEXT_BYTES {
                        stream_error = Some("流式译文超出长度上限，已中止接收".into());
                        break;
                    }
                    acc.push_str(&delta);
                }
                SseEvent::Finish(reason) => {
                    finish_reason = Some(reason);
                }
                SseEvent::Done => {
                    saw_done = true;
                }
                SseEvent::Error(err) if stream_error.is_none() => {
                    stream_error = Some(err);
                }
                _ => {}
            }
        }
    }

    finalize_stream_outcome(
        &mut res,
        &acc,
        saw_done,
        finish_reason,
        stream_error,
        &raw_sample,
    );
    res
}

fn finalize_stream_outcome(
    res: &mut TranslationResult,
    acc: &str,
    saw_done: bool,
    finish_reason: Option<FinishReason>,
    stream_error: Option<String>,
    raw_sample: &[u8],
) {
    let trimmed = acc.trim().to_string();
    if !trimmed.is_empty() {
        res.translated_text = trimmed;
        if let Some(err) = stream_error {
            res.error = Some(err);
        } else if finish_reason == Some(FinishReason::Length) {
            res.error = Some("输出达到模型长度上限，译文可能被截断".into());
        } else if !saw_done && finish_reason != Some(FinishReason::Stop) {
            res.error = Some("流式响应提前中断，译文可能不完整".into());
        }
        return;
    }

    if let Some(err) = stream_error {
        res.error = Some(format!("接口返回错误: {}", truncate_chars(&err, 180)));
        return;
    }

    let raw_str = String::from_utf8_lossy(raw_sample);
    match parse_fallback_body(&raw_str) {
        Ok(text_out) => res.translated_text = text_out,
        Err(err) => res.error = Some(err),
    }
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
        assert!(build_system_prompt("", "auto", "中文").contains("中文"));
        assert!(!build_system_prompt("", "auto", "中文").contains("德语"));
        let explicit_de = build_system_prompt("", "de", "中文");
        assert!(explicit_de.contains("德语") && explicit_de.contains("中文"));
        assert_eq!(
            build_system_prompt("Translate {source_lang} to {target_lang} concisely.", "en", "英文"),
            "Translate 英语 to 英文 concisely."
        );
        assert_eq!(
            build_system_prompt("学术风格翻译", "auto", "中文"),
            "学术风格翻译\n\n目标语言：中文"
        );
        assert_eq!(
            build_system_prompt("学术风格翻译", "de", "中文"),
            "学术风格翻译\n\n源语言：德语；目标语言：中文"
        );
    }

    #[test]
    fn sse_parser_and_finalize_distinguish_stop_length_and_premature_eof() {
        let mut p = SseLineParser::default();
        let evs = p.feed(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n",
        );
        assert_eq!(
            evs,
            vec![
                SseEvent::Delta("hi".into()),
                SseEvent::Finish(FinishReason::Stop)
            ]
        );

        // No [DONE], but finish_reason=stop -> complete success
        let mut r_stop = empty_result("openai", "hi", "zh-CN");
        finalize_stream_outcome(&mut r_stop, "你好", false, Some(FinishReason::Stop), None, b"");
        assert_eq!(r_stop.translated_text, "你好");
        assert!(r_stop.error.is_none());

        // Premature EOF without [DONE] or finish_reason -> keeps partial text & marks error
        let mut r_eof = empty_result("openai", "hi", "zh-CN");
        finalize_stream_outcome(&mut r_eof, "你好一", false, None, None, b"");
        assert_eq!(r_eof.translated_text, "你好一");
        assert!(r_eof.error.is_some());

        // finish_reason=length -> keeps partial text & marks length error
        let mut r_len = empty_result("openai", "hi", "zh-CN");
        finalize_stream_outcome(
            &mut r_len,
            "截断译文",
            true,
            Some(FinishReason::Length),
            None,
            b"",
        );
        assert_eq!(r_len.translated_text, "截断译文");
        assert!(r_len.error.as_deref().unwrap_or("").contains("长度上限"));
    }

    #[test]
    fn fallback_body_rejects_empty_or_error_200_and_parses_long_json() {
        assert!(parse_fallback_body("").is_err());
        assert!(parse_fallback_body("<html>404</html>").is_err());
        let err = parse_fallback_body(r#"{"error":{"message":"Invalid API key"}}"#).unwrap_err();
        assert!(err.contains("Invalid API key"));
        let long_text = "译文".repeat(3000);
        let long_json = format!(
            r#"{{"choices":[{{"message":{{"content":"{long_text}"}}}}]}}"#
        );
        assert!(long_json.len() > 4096);
        let ok = parse_fallback_body(&long_json).unwrap();
        assert_eq!(ok, long_text);
    }
}
