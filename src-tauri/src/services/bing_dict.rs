use regex::Regex;

use super::{empty_result, ExampleSentence, Phonetic, TranslationResult, WordExchange, WordPart};

fn decode_html_entities(s: &str) -> String {
    let dec_re = Regex::new(r"&#(\d+);").unwrap();
    let hex_re = Regex::new(r"&#[xX]([0-9a-fA-F]+);").unwrap();
    let step1 = dec_re.replace_all(s, |caps: &regex::Captures| {
        caps[1]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| if c == '\u{00a0}' { ' '.to_string() } else { c.to_string() })
            .unwrap_or_default()
    });
    let step2 = hex_re.replace_all(&step1, |caps: &regex::Captures| {
        u32::from_str_radix(&caps[1], 16)
            .ok()
            .and_then(char::from_u32)
            .map(|c| if c == '\u{00a0}' { ' '.to_string() } else { c.to_string() })
            .unwrap_or_default()
    });
    step2
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn strip_html(s: &str) -> String {
    let tag_re = Regex::new(r"<[^>]+>").unwrap();
    let ws_re = Regex::new(r"\s+").unwrap();
    let plain = tag_re.replace_all(s, "");
    let unescaped = decode_html_entities(&plain);
    ws_re.replace_all(&unescaped, " ").trim().to_string()
}

fn clean_phonetic_text(raw: &str) -> String {
    let s = strip_html(raw);
    s.trim_start_matches(&['美', '英', '国', '：', ':', ' '][..])
        .trim()
        .to_string()
}

/// Bing Dictionary (https://cn.bing.com/dict/search) — free, no API key required.
/// Extracts US/UK phonetics, multi-POS Chinese/English definitions, word exchanges, and bilingual examples.
pub async fn translate(
    http: &reqwest::Client,
    text: &str,
    _from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("bing_dict", text, to_lang);
    let q = text.trim();
    if q.is_empty() {
        return res;
    }

    let resp = match http
        .get("https://cn.bing.com/dict/search")
        .query(&[("q", q)])
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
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
    let html = match resp.text().await {
        Ok(t) => t,
        Err(e) => {
            res.error = Some(e.to_string());
            return res;
        }
    };

    // 1. Phonetics (US / UK)
    let pr_us_re = Regex::new(r#"class="hd_prUS[^"]*">([^<]+)<"#).unwrap();
    let pr_uk_re = Regex::new(r#"class="hd_pr(?: [^"]*)?">([^<]+)<"#).unwrap();
    if let Some(c) = pr_us_re.captures(&html) {
        let txt = clean_phonetic_text(&c[1]);
        if !txt.is_empty() {
            res.phonetics.push(Phonetic {
                text: txt,
                accent: "US".into(),
                audio_url: String::new(),
            });
        }
    }
    if let Some(c) = pr_uk_re.captures(&html) {
        let txt = clean_phonetic_text(&c[1]);
        if !txt.is_empty() && !res.phonetics.iter().any(|p| p.text == txt) {
            res.phonetics.push(Phonetic {
                text: txt,
                accent: "UK".into(),
                audio_url: String::new(),
            });
        }
    }

    // 2. Parts of speech & definitions
    let pos_def_re =
        Regex::new(r#"(?s)<li><span class="pos[^"]*">([^<]+)</span><span class="def[^"]*">(.*?)</span></li>"#)
            .unwrap();
    let mut lines: Vec<String> = Vec::new();
    for cap in pos_def_re.captures_iter(&html).take(8) {
        let pos = strip_html(&cap[1]);
        let def = strip_html(&cap[2]);
        if def.is_empty() {
            continue;
        }
        if lines.len() < 3 {
            lines.push(if pos.is_empty() {
                def.clone()
            } else {
                format!("{pos} {def}")
            });
        }
        res.parts.push(WordPart {
            pos,
            means: vec![def],
        });
    }

    // 3. Word forms / exchanges (div class="hd_if")
    let if_re = Regex::new(r#"(?s)<div class="hd_if">(.*?)</div>"#).unwrap();
    let ex_item_re = Regex::new(r#"(?s)<span>([^<]+)</span>\s*<a[^>]*>([^<]+)</a>"#).unwrap();
    if let Some(block) = if_re.captures(&html) {
        for item in ex_item_re.captures_iter(&block[1]) {
            let name = strip_html(&item[1]).trim_end_matches(&['：', ':'][..]).to_string();
            let val = strip_html(&item[2]);
            if !name.is_empty() && !val.is_empty() {
                res.exchanges.push(WordExchange { name, value: val });
            }
        }
    }

    // 4. Bilingual examples (div class="se_li")
    let ex_re = Regex::new(
        r#"(?s)<div class="sen_en[^"]*">(.*?)</div>\s*<div class="sen_cn[^"]*">(.*?)</div>"#,
    )
    .unwrap();
    for cap in ex_re.captures_iter(&html).take(3) {
        let src = strip_html(&cap[1]);
        let tgt = strip_html(&cap[2]);
        if !src.is_empty() {
            res.examples.push(ExampleSentence {
                source: src,
                target: tgt,
            });
        }
    }

    if res.parts.is_empty() && lines.is_empty() {
        res.error = Some("Bing 词典未收录该词条".into());
    } else {
        res.translated_text = lines.join("\n");
    }
    res
}
