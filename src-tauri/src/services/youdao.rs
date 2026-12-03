use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;
use std::time::Duration;

use super::{empty_result, ExampleSentence, Phonetic, TranslationResult, WordExchange, WordPart};

static POS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([a-zA-Z]+\.)\s*(.*)$").unwrap());
static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());

pub async fn translate(
    http: &reqwest::Client,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("youdao", text, to_lang);
    let le = if from_lang == "ja" || to_lang == "ja" {
        "jap"
    } else if from_lang == "ko" || to_lang == "ko" {
        "ko"
    } else if from_lang == "fr" || to_lang == "fr" {
        "fr"
    } else {
        "en"
    };

    let resp = match http
        .get("https://dict.youdao.com/jsonapi_s")
        .timeout(Duration::from_secs(25))
        .query(&[
            ("doctype", "json"),
            ("jsonversion", "4"),
            ("q", text),
            ("le", le),
        ])
        .header("Referer", "https://dict.youdao.com/")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            res.error = Some(e.to_string());
            return res;
        }
    };

    if !resp.status().is_success() {
        res.error = Some(format!("HTTP {}", resp.status()));
        return res;
    }

    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            res.error = Some(e.to_string());
            return res;
        }
    };

    let mut lines: Vec<String> = Vec::new();
    if let Some(tran) = data.pointer("/fanyi/tran").and_then(|v| v.as_str()) {
        if !tran.trim().is_empty() {
            lines.push(tran.trim().to_string());
        }
    }

    if let Some(w) = data.pointer("/ec/word/0") {
        if let Some(us) = w.get("usphone").and_then(|v| v.as_str()) {
            if !us.is_empty() {
                res.phonetics.push(Phonetic {
                    text: format!("/{us}/"),
                    accent: "US".into(),
                    audio_url: format!("https://dict.youdao.com/dictvoice?audio={}&type=2", text),
                });
            }
        }
        if let Some(uk) = w.get("ukphone").and_then(|v| v.as_str()) {
            if !uk.is_empty() {
                res.phonetics.push(Phonetic {
                    text: format!("/{uk}/"),
                    accent: "UK".into(),
                    audio_url: format!("https://dict.youdao.com/dictvoice?audio={}&type=1", text),
                });
            }
        }
        if let Some(trs) = w.get("trs").and_then(|v| v.as_array()) {
            for item in trs {
                if let Some(raw) = item.pointer("/tr/0/l/i/0").and_then(|v| v.as_str()) {
                    let s = raw.trim();
                    if let Some(caps) = POS_RE.captures(s) {
                        res.parts.push(WordPart {
                            pos: caps[1].to_string(),
                            means: vec![caps[2].to_string()],
                        });
                    } else if !s.is_empty() {
                        res.parts.push(WordPart {
                            pos: String::new(),
                            means: vec![s.to_string()],
                        });
                    }
                    if lines.is_empty() && !s.is_empty() {
                        lines.push(s.to_string());
                    }
                }
            }
        }
        // Word forms / exchanges (e.g. 复数, 过去式, 过去分词, 现在分词, 比较级)
        if let Some(wfs) = w.get("wfs").and_then(|v| v.as_array()) {
            for item in wfs {
                if let (Some(n), Some(v)) = (
                    item.pointer("/wf/name").and_then(|x| x.as_str()),
                    item.pointer("/wf/value").and_then(|x| x.as_str()),
                ) {
                    if !n.trim().is_empty() && !v.trim().is_empty() {
                        res.exchanges.push(WordExchange {
                            name: n.trim().to_string(),
                            value: v.trim().to_string(),
                        });
                    }
                }
            }
        }
    }

    // Bilingual example sentences
    if let Some(pairs) = data
        .pointer("/blng_sents_part/sentence-pair")
        .and_then(|v| v.as_array())
    {
        for pair in pairs.iter().take(3) {
            let src = pair
                .get("sentence")
                .and_then(|v| v.as_str())
                .map(|s| TAG_RE.replace_all(s, "").trim().to_string())
                .unwrap_or_default();
            let tgt = pair
                .get("sentence-translation")
                .and_then(|v| v.as_str())
                .map(|s| TAG_RE.replace_all(s, "").trim().to_string())
                .unwrap_or_default();
            if !src.is_empty() {
                res.examples.push(ExampleSentence {
                    source: src,
                    target: tgt,
                });
            }
        }
    }

    // Chinese -> English
    if res.parts.is_empty() {
        if let Some(trs) = data.pointer("/ce/word/0/trs").and_then(|v| v.as_array()) {
            let mut means = Vec::new();
            for item in trs.iter().take(6) {
                if let Some(tokens) = item.pointer("/tr/0/l/i").and_then(|v| v.as_array()) {
                    let joined: String = tokens
                        .iter()
                        .filter_map(|t| {
                            t.as_str()
                                .or_else(|| t.get("#text").and_then(|x| x.as_str()))
                        })
                        .collect();
                    let s = joined.trim();
                    if !s.is_empty() {
                        means.push(s.to_string());
                    }
                }
            }
            if !means.is_empty() {
                if lines.is_empty() {
                    lines.extend(means.iter().take(3).cloned());
                }
                res.parts.push(WordPart {
                    pos: String::new(),
                    means,
                });
            }
        }
    }

    // Web translations fallback
    if lines.is_empty() {
        if let Some(wt) = data
            .pointer("/web_trans/web-translation/0/trans")
            .and_then(|v| v.as_array())
        {
            let vals: Vec<String> = wt
                .iter()
                .filter_map(|v| v.get("value").and_then(|x| x.as_str()))
                .take(3)
                .map(|s| s.to_string())
                .collect();
            if !vals.is_empty() {
                lines.push(vals.join("; "));
            }
        }
    }

    res.translated_text = lines.join("\n");
    res
}
