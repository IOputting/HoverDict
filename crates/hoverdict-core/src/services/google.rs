use serde_json::Value;
use std::time::Duration;

use super::{empty_result, sanitize_reqwest_error, TranslationResult, WordPart};

pub async fn translate(
    http: &reqwest::Client,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("google", text, to_lang);
    let sl = if from_lang.is_empty() { "auto" } else { from_lang };
    let tl = if to_lang.is_empty() || to_lang == "auto" {
        "zh-CN"
    } else {
        to_lang
    };

    let resp = match http
        .get("https://translate.googleapis.com/translate_a/single")
        .timeout(Duration::from_secs(25))
        .query(&[
            ("client", "gtx"),
            ("sl", sl),
            ("tl", tl),
            ("hl", tl),
            ("ie", "UTF-8"),
            ("oe", "UTF-8"),
            ("dt", "t"),
            ("dt", "bd"),
            ("q", text),
        ])
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            res.error = Some(sanitize_reqwest_error(e));
            return res;
        }
    };

    if resp.status().as_u16() == 429 {
        // The web fallback endpoint only parses single-segment JSON replies and can mask
        // HTTP 429 or drop lines on multi-line/tagged overlay batches.
        if text.contains('\n') || text.contains("{{HD") {
            res.error = Some("HTTP 429 Too Many Requests".into());
            return res;
        }
        let mut fb = translate_web_fallback(http, text, sl, tl).await;
        if fb.error.is_some() || fb.translated_text.trim().is_empty() {
            fb.error = Some("HTTP 429 Too Many Requests".into());
            fb.translated_text.clear();
        }
        return fb;
    }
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

    let mut out = String::new();
    if let Some(segs) = data.get(0).and_then(|v| v.as_array()) {
        for seg in segs {
            if let Some(s) = seg.get(0).and_then(|v| v.as_str()) {
                out.push_str(s);
            }
        }
    }
    if let Some(det) = data.get(2).and_then(|v| v.as_str()) {
        res.detected_lang = det.to_string();
    }
    if let Some(dict) = data.get(1).and_then(|v| v.as_array()) {
        for item in dict {
            let pos = item.get(0).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let means: Vec<String> = item
                .get(1)
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .take(6)
                        .collect()
                })
                .unwrap_or_default();
            if !means.is_empty() {
                res.parts.push(WordPart { pos, means });
            }
        }
    }

    res.translated_text = out.trim().to_string();
    res
}

async fn translate_web_fallback(
    http: &reqwest::Client,
    text: &str,
    sl: &str,
    tl: &str,
) -> TranslationResult {
    let mut res = empty_result("google", text, tl);
    let resp = match http
        .get("https://clients5.google.com/translate_a/t")
        .timeout(Duration::from_secs(25))
        .query(&[
            ("client", "dict-chrome-ex"),
            ("sl", sl),
            ("tl", tl),
            ("q", text),
        ])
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
    if let Ok(data) = super::read_bounded_json(resp, super::MAX_JSON_BODY_BYTES).await {
        if let Some(s) = data
            .pointer("/0/0")
            .and_then(|v| v.as_str())
            .or_else(|| data.pointer("/0").and_then(|v| v.as_str()))
        {
            res.translated_text = s.trim().to_string();
        }
    }
    res
}
