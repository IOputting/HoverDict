use serde_json::Value;
use std::time::Duration;

use super::{
    empty_result, sanitize_reqwest_error, ExampleSentence, Phonetic, TranslationResult, WordPart,
};

/// Free Dictionary API (https://dictionaryapi.dev/) — free, no API key required.
/// Returns rich English phonetics (with audio), multiple parts of speech, definitions, and examples.
pub async fn translate(
    http: &reqwest::Client,
    text: &str,
    _from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("freedict", text, to_lang);
    let word = text.trim();
    if word.is_empty() || word.split_whitespace().count() > 3 || !word.is_ascii() {
        res.error = Some("Free Dictionary 仅支持英文单词或短语查询".into());
        return res;
    }

    let mut parsed =
        url::Url::parse("https://api.dictionaryapi.dev/api/v2/entries/en/").expect("static url");
    if let Ok(mut segs) = parsed.path_segments_mut() {
        segs.pop_if_empty().push(word);
    }
    let url = parsed.to_string();
    let resp = match http.get(&url).timeout(Duration::from_secs(25)).send().await {
        Ok(r) => r,
        Err(e) => {
            res.error = Some(sanitize_reqwest_error(e));
            return res;
        }
    };
    if resp.status().as_u16() == 404 {
        res.error = Some("未收录该词条".into());
        return res;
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

    let Some(entries) = data.as_array() else {
        res.error = Some("无有效释义".into());
        return res;
    };

    let mut summary: Vec<String> = Vec::new();
    for entry in entries.iter().take(2) {
        if let Some(phs) = entry.get("phonetics").and_then(|v| v.as_array()) {
            for p in phs {
                let ptxt = p.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
                let audio = p.get("audio").and_then(|v| v.as_str()).unwrap_or("").trim();
                if ptxt.is_empty() && audio.is_empty() {
                    continue;
                }
                let accent = if audio.contains("-us") {
                    "US"
                } else if audio.contains("-uk") {
                    "UK"
                } else {
                    ""
                };
                if !res.phonetics.iter().any(|x| x.text == ptxt && x.audio_url == audio) {
                    res.phonetics.push(Phonetic {
                        text: if ptxt.is_empty() { "发音".into() } else { ptxt.to_string() },
                        accent: accent.into(),
                        audio_url: audio.to_string(),
                    });
                }
                if res.phonetics.len() >= 2 {
                    break;
                }
            }
        }

        if let Some(meanings) = entry.get("meanings").and_then(|v| v.as_array()) {
            for m in meanings {
                let pos = m
                    .get("partOfSpeech")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let short_pos = match pos {
                    "noun" => "n.",
                    "verb" => "v.",
                    "adjective" => "adj.",
                    "adverb" => "adv.",
                    "pronoun" => "pron.",
                    "preposition" => "prep.",
                    "conjunction" => "conj.",
                    "interjection" => "int.",
                    other => other,
                };
                let mut means = Vec::new();
                if let Some(defs) = m.get("definitions").and_then(|v| v.as_array()) {
                    for d in defs.iter().take(4) {
                        if let Some(def) = d.get("definition").and_then(|v| v.as_str()) {
                            let s = def.trim();
                            if !s.is_empty() {
                                if summary.len() < 2 {
                                    summary.push(if short_pos.is_empty() {
                                        s.to_string()
                                    } else {
                                        format!("{short_pos} {s}")
                                    });
                                }
                                means.push(s.to_string());
                            }
                        }
                        if res.examples.len() < 3 {
                            if let Some(ex) = d.get("example").and_then(|v| v.as_str()) {
                                let ex = ex.trim();
                                if !ex.is_empty() {
                                    res.examples.push(ExampleSentence {
                                        source: ex.to_string(),
                                        target: String::new(),
                                    });
                                }
                            }
                        }
                    }
                }
                if !means.is_empty() {
                    res.parts.push(WordPart {
                        pos: short_pos.to_string(),
                        means,
                    });
                }
            }
        }
    }

    res.translated_text = summary.join("\n");
    res
}
