use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;
use std::time::Duration;

use super::{empty_result, ExampleSentence, Phonetic, TranslationResult, WordExchange, WordPart};
use crate::core::text::decode_html_entities;

static POS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([a-zA-Z]+\.)\s*(.*)$").unwrap());
static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static MOBILE_LIST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<ul\s+id="translateResult"[^>]*>(.*?)</ul>"#).unwrap());
static MOBILE_LI_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<li>(.*?)</li>").unwrap());

fn encode_query_component(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn levenshtein_ascii_ci(a: &str, b: &str) -> usize {
    let aa: Vec<u8> = a.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let bb: Vec<u8> = b.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let (m, n) = (aa.len(), bb.len());
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if aa[i - 1] == bb[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// Query Youdao's lightweight spell-suggestion endpoint when hover OCR produces an
/// English word that yields no dictionary result (e.g. a 1-2 char OCR typo).
pub async fn fetch_spell_suggestion(http: &reqwest::Client, word: &str) -> Option<String> {
    let q = word.trim();
    if q.len() < 4 || q.len() > 32 || !q.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let url = format!(
        "https://dict.youdao.com/suggest?num=3&doctype=json&q={}",
        encode_query_component(q)
    );
    let resp = tokio::time::timeout(Duration::from_millis(1500), http.get(&url).send())
        .await
        .ok()?
        .ok()?;
    let data: Value = tokio::time::timeout(Duration::from_millis(1200), resp.json::<Value>())
        .await
        .ok()?
        .ok()?;
    let entries = data.get("data")?.get("entries")?.as_array()?;
    let mut best: Option<(usize, String)> = None;
    for item in entries {
        let Some(entry) = item.get("entry").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        if entry.is_empty()
            || entry.eq_ignore_ascii_case(q)
            || !entry.bytes().all(|b| b.is_ascii_alphabetic())
        {
            continue;
        }
        let dist = levenshtein_ascii_ci(q, entry);
        let max_len = q.len().max(entry.len());
        if dist <= 2 && dist * 3 <= max_len && best.as_ref().map(|(d, _)| dist < *d).unwrap_or(true)
        {
            best = Some((dist, entry.to_string()));
        }
    }
    best.map(|(_, s)| s)
}

/// Returns true when `text` looks like a sentence or paragraph rather than a single dictionary
/// headword / short idiom.
fn is_sentence_query(text: &str) -> bool {
    let q = text.trim();
    if q.is_empty() {
        return false;
    }
    if q.contains('\n') || q.contains('\r') {
        return true;
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.len() > 3 {
        return true;
    }
    let char_count = q.chars().count();
    if char_count > 36 {
        return true;
    }
    let has_cjk = q
        .chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3040}'..='\u{30FF}').contains(&c));
    if has_cjk && char_count > 8 {
        return true;
    }
    // Sentence punctuation with multiple words (e.g. "This is fine.", "How are you?")
    if words.len() >= 2
        && q.chars()
            .any(|c| matches!(c, '.' | '!' | '?' | ',' | ';' | ':' | '。' | '！' | '？' | '，' | '；'))
    {
        return true;
    }
    if has_cjk
        && q.chars()
            .any(|c| matches!(c, '。' | '！' | '？' | '，' | '；' | '：'))
    {
        return true;
    }
    false
}

fn normalize_cmp(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Verify that Youdao's response actually echoes our query.
/// `dict.youdao.com/jsonapi_s` occasionally returns poisoned responses with a completely unrelated
/// random word (e.g. `input: "Phosphorus"` or `"H"` for `"Open in browser"`).
fn response_matches_query(data: &Value, query: &str) -> bool {
    let Some(inp) = data.get("input").and_then(|v| v.as_str()) else {
        return false;
    };
    normalize_cmp(inp) == normalize_cmp(query)
}

fn map_mobile_type(from_lang: &str, to_lang: &str) -> &'static str {
    match (from_lang, to_lang) {
        ("en", "zh-CN") | ("en", "zh-TW") => "EN2ZH_CN",
        ("zh-CN", "en") | ("zh-TW", "en") => "ZH_CN2EN",
        ("ja", "zh-CN") | ("ja", "zh-TW") => "JA2ZH_CN",
        ("zh-CN", "ja") | ("zh-TW", "ja") => "ZH_CN2JA",
        ("ko", "zh-CN") | ("ko", "zh-TW") => "KR2ZH_CN",
        ("zh-CN", "ko") | ("zh-TW", "ko") => "ZH_CN2KR",
        ("fr", "zh-CN") | ("fr", "zh-TW") => "FR2ZH_CN",
        ("zh-CN", "fr") | ("zh-TW", "fr") => "ZH_CN2FR",
        ("de", "zh-CN") | ("de", "zh-TW") => "DE2ZH_CN",
        ("es", "zh-CN") | ("es", "zh-TW") => "SP2ZH_CN",
        ("ru", "zh-CN") | ("ru", "zh-TW") => "RU2ZH_CN",
        _ => "AUTO",
    }
}

fn parse_mobile_translate_html(html: &str) -> Option<String> {
    let list_caps = MOBILE_LIST_RE.captures(html)?;
    let mut lines = Vec::new();
    for cap in MOBILE_LI_RE.captures_iter(&list_caps[1]) {
        let plain = TAG_RE.replace_all(&cap[1], "");
        let decoded = decode_html_entities(&plain);
        let trimmed = decoded.trim();
        if !trimmed.is_empty() {
            lines.push(trimmed.to_string());
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

async fn translate_mobile_web(
    http: &reqwest::Client,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> Result<String, String> {
    let ytype = map_mobile_type(from_lang, to_lang);
    let resp = http
        .post("https://m.youdao.com/translate")
        .timeout(Duration::from_secs(20))
        .header("Referer", "https://m.youdao.com/translate")
        .form(&[("inputtext", text), ("type", ytype)])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let html = resp.text().await.map_err(|e| e.to_string())?;
    parse_mobile_translate_html(&html).ok_or_else(|| "有道翻译未返回有效译文".to_string())
}

fn extract_ec_word(data: &Value) -> Option<&Value> {
    let word = data.pointer("/ec/word")?;
    if word.is_object() {
        Some(word)
    } else if let Some(arr) = word.as_array() {
        arr.first()
    } else {
        None
    }
}

fn parse_dict_json(data: &Value, text: &str, res: &mut TranslationResult) {
    let mut lines: Vec<String> = Vec::new();
    let encoded_audio = encode_query_component(text);

    if let Some(w) = extract_ec_word(data) {
        if let Some(us) = w.get("usphone").and_then(|v| v.as_str()) {
            if !us.is_empty() {
                res.phonetics.push(Phonetic {
                    text: format!("/{us}/"),
                    accent: "US".into(),
                    audio_url: format!("https://dict.youdao.com/dictvoice?audio={encoded_audio}&type=2"),
                });
            }
        }
        if let Some(uk) = w.get("ukphone").and_then(|v| v.as_str()) {
            if !uk.is_empty() {
                res.phonetics.push(Phonetic {
                    text: format!("/{uk}/"),
                    accent: "UK".into(),
                    audio_url: format!("https://dict.youdao.com/dictvoice?audio={encoded_audio}&type=1"),
                });
            }
        }
        if let Some(trs) = w.get("trs").and_then(|v| v.as_array()) {
            for item in trs {
                // jsonversion=2 format: {"tr": [{"l": {"i": ["n. ..."]}}]}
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
                } else if let Some(tran) = item.get("tran").and_then(|v| v.as_str()) {
                    // jsonversion=4 object format: {"pos": "v.", "tran": "..."}
                    let pos = item
                        .get("pos")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let s = tran.trim();
                    if !s.is_empty() {
                        if lines.is_empty() {
                            lines.push(if pos.is_empty() {
                                s.to_string()
                            } else {
                                format!("{pos} {s}")
                            });
                        }
                        res.parts.push(WordPart {
                            pos,
                            means: vec![s.to_string()],
                        });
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

    // Bilingual example sentences (only when we actually matched a dictionary entry)
    if !res.parts.is_empty() {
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
    }

    // Web translations fallback — only accept when the key actually matches our query
    if lines.is_empty() {
        if let Some(first_wt) = data.pointer("/web_trans/web-translation/0") {
            let key_matches = first_wt
                .get("key")
                .and_then(|v| v.as_str())
                .map(|k| normalize_cmp(k) == normalize_cmp(text))
                .unwrap_or(false);
            if key_matches {
                if let Some(wt) = first_wt.get("trans").and_then(|v| v.as_array()) {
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
        }
    }

    res.translated_text = lines.join("\n");
}

pub async fn translate(
    http: &reqwest::Client,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("youdao", text, to_lang);
    let q = text.trim();
    if q.is_empty() {
        return res;
    }

    let le = if from_lang == "ja" || to_lang == "ja" {
        "jap"
    } else if from_lang == "ko" || to_lang == "ko" {
        "ko"
    } else if from_lang == "fr" || to_lang == "fr" {
        "fr"
    } else {
        "en"
    };

    // Sentence / paragraph path: always return a clean sentence translation, never a
    // dictionary-word card (and never trust poisoned `jsonapi_s` responses where `input != q`).
    if is_sentence_query(q) {
        if let Ok(resp) = http
            .get("https://dict.youdao.com/jsonapi_s")
            .timeout(Duration::from_secs(15))
            .query(&[
                ("doctype", "json"),
                ("jsonversion", "4"),
                ("q", q),
                ("le", le),
            ])
            .header("Referer", "https://dict.youdao.com/")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(data) = resp.json::<Value>().await {
                    if response_matches_query(&data, q) {
                        if let Some(tran) = data.pointer("/fanyi/tran").and_then(|v| v.as_str()) {
                            let t = tran.trim();
                            if !t.is_empty() {
                                res.translated_text = t.to_string();
                                return res;
                            }
                        }
                    }
                }
            }
        }

        match translate_mobile_web(http, q, from_lang, to_lang).await {
            Ok(tran) => res.translated_text = tran,
            Err(e) => res.error = Some(e),
        }
        return res;
    }

    // Word / short phrase path: `jsonapi` (v2) never poisons `input` and provides full
    // phonetics, multi-POS definitions, word exchanges, and bilingual example sentences.
    if let Ok(resp) = http
        .get("https://dict.youdao.com/jsonapi")
        .timeout(Duration::from_secs(15))
        .query(&[
            ("doctype", "json"),
            ("jsonversion", "2"),
            ("q", q),
            ("le", le),
        ])
        .header("Referer", "https://dict.youdao.com/")
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(data) = resp.json::<Value>().await {
                if response_matches_query(&data, q) {
                    parse_dict_json(&data, q, &mut res);
                    if !res.translated_text.is_empty() || !res.parts.is_empty() {
                        return res;
                    }
                }
            }
        }
    }

    // Fallback for short phrases / non-EN pairs not in the dictionary (e.g. "Open in browser")
    match translate_mobile_web(http, q, from_lang, to_lang).await {
        Ok(tran) => res.translated_text = tran,
        Err(e) => res.error = Some(e),
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentence_detection_distinguishes_words_and_sentences() {
        assert!(!is_sentence_query("run"));
        assert!(!is_sentence_query("hello"));
        assert!(!is_sentence_query("测试"));
        assert!(!is_sentence_query("Open in browser"));
        assert!(!is_sentence_query("Good morning everyone"));
        assert!(is_sentence_query("Hello world, how are you doing today?"));
        assert!(is_sentence_query("This is a test."));
        assert!(is_sentence_query("First line.\nSecond line."));
        assert!(is_sentence_query("你好，今天天气怎么样？"));
        assert!(is_sentence_query("这是一个很长的中文句子测试"));
    }

    #[test]
    fn response_matches_query_rejects_poisoned_youdao_word() {
        let poisoned = serde_json::json!({
            "input": "Phosphorus",
            "ec": {"word": [{"usphone": "ˈfɑːsfərəs"}]}
        });
        assert!(!response_matches_query(&poisoned, "Open in browser"));

        let valid = serde_json::json!({
            "input": "Open in browser",
            "fanyi": {"tran": "在浏览器中打开"}
        });
        assert!(response_matches_query(&valid, "open  in browser"));
    }

    #[test]
    fn parse_dict_json_supports_v2_array_and_v4_object() {
        let v2 = serde_json::json!({
            "input": "run",
            "ec": {
                "word": [{
                    "usphone": "rʌn",
                    "ukphone": "rʌn",
                    "trs": [{"tr": [{"l": {"i": ["v. 跑，奔跑"]}}]}],
                    "wfs": [{"wf": {"name": "过去式", "value": "ran"}}]
                }]
            }
        });
        let mut r2 = empty_result("youdao", "run", "zh-CN");
        parse_dict_json(&v2, "run", &mut r2);
        assert_eq!(r2.phonetics.len(), 2);
        assert_eq!(r2.parts.len(), 1);
        assert_eq!(r2.parts[0].pos, "v.");
        assert_eq!(r2.exchanges.len(), 1);
        assert_eq!(r2.exchanges[0].value, "ran");

        let v4 = serde_json::json!({
            "input": "take it",
            "ec": {
                "word": {
                    "usphone": "teɪk ɪt",
                    "trs": [{"pos": "v.", "tran": "接受"}]
                }
            }
        });
        let mut r4 = empty_result("youdao", "take it", "zh-CN");
        parse_dict_json(&v4, "take it", &mut r4);
        assert_eq!(r4.phonetics.len(), 1);
        assert!(r4.phonetics[0].audio_url.contains("take+it"));
        assert_eq!(r4.parts.len(), 1);
        assert_eq!(r4.parts[0].pos, "v.");
        assert_eq!(r4.parts[0].means, vec!["接受"]);
    }

    #[test]
    fn parse_mobile_html_decodes_entities() {
        let html = r#"<ul id="translateResult"><li>Hello &amp; &lt;world&gt;</li></ul>"#;
        assert_eq!(
            parse_mobile_translate_html(html).as_deref(),
            Some("Hello & <world>")
        );
    }
}
