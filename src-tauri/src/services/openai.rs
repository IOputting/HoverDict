use futures_util::StreamExt;
use serde_json::Value;

use crate::core::config::ServiceConfig;
use crate::core::lang::lang_label;

use super::{empty_result, TranslationResult};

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
    let system_prompt = format!(
        "你是专业翻译助手。请将用户输入精准、自然地翻译为{}。保留原有段落格式与代码，只输出译文，不要附加任何解释或引号。",
        target_name
    );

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
        res.error = Some(format!("HTTP {status}: {}", &body[..body.len().min(200)]));
        return res;
    }

    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    let mut acc = String::new();

    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                res.error = Some(e.to_string());
                return res;
            }
        };
        buf.push_str(&String::from_utf8_lossy(&bytes));
        while let Some(pos) = buf.find('\n') {
            let line = buf[..pos].trim().to_string();
            buf.drain(..=pos);
            if !line.starts_with("data:") {
                continue;
            }
            let data_str = line[5..].trim();
            if data_str == "[DONE]" {
                break;
            }
            if let Ok(obj) = serde_json::from_str::<Value>(data_str) {
                if let Some(delta) = obj
                    .pointer("/choices/0/delta/content")
                    .and_then(|v| v.as_str())
                {
                    acc.push_str(delta);
                    let partial = TranslationResult {
                        query_id,
                        service_id: service_id.to_string(),
                        service_name: service_name.to_string(),
                        icon: icon.to_string(),
                        original_text: text.to_string(),
                        translated_text: acc.clone(),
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
                }
            }
        }
    }

    res.translated_text = acc.trim().to_string();
    res
}
