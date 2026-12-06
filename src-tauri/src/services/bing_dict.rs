use regex::Regex;
use std::sync::LazyLock;
use std::time::Duration;

use super::{empty_result, ExampleSentence, Phonetic, TranslationResult, WordExchange, WordPart};

static DEC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&#(\d+);").unwrap());
static HEX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&#[xX]([0-9a-fA-F]+);").unwrap());
static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static PR_US_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"class="hd_prUS[^"]*">([^<]+)<"#).unwrap());
static PR_UK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"class="hd_pr(?: [^"]*)?">([^<]+)<"#).unwrap());
static POS_DEF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<li><span class="pos[^"]*">([^<]+)</span><span class="def[^"]*">(.*?)</span></li>"#)
        .unwrap()
});
static IF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<div class="hd_if">(.*?)</div>"#).unwrap());
static EX_ITEM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<span>([^<]+)</span>\s*<a[^>]*>([^<]+)</a>"#).unwrap());
static EX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<div class="sen_en[^"]*">(.*?)</div>\s*<div class="sen_cn[^"]*">(.*?)</div>"#)
        .unwrap()
});

fn decode_html_entities(s: &str) -> String {
    let step1 = DEC_RE.replace_all(s, |caps: &regex::Captures| {
        caps[1]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| if c == '\u{00a0}' { ' '.to_string() } else { c.to_string() })
            .unwrap_or_default()
    });
    let step2 = HEX_RE.replace_all(&step1, |caps: &regex::Captures| {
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
    let plain = TAG_RE.replace_all(s, "");
    let unescaped = decode_html_entities(&plain);
    WS_RE.replace_all(&unescaped, " ").trim().to_string()
}

fn clean_phonetic_text(raw: &str) -> String {
    let s = strip_html(raw);
    s.trim_start_matches(&['美', '英', '国', '：', ':', ' '][..])
        .trim()
        .to_string()
}

/// Bing Dictionary (`cn.bing.com` / `www.bing.com`) — free, no API key required.
/// Extracts US/UK phonetics, multi-POS Chinese/English definitions, word exchanges, and bilingual examples.
pub async fn translate(
    http: &reqwest::Client,
    endpoint: &str,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("bing_dict", text, to_lang);
    let q = text.trim();
    if q.is_empty() {
        return res;
    }

    // Bing Dictionary is designed for single words / short phrases. For long sentences,
    // immediately delegate to Bing Translator instead of downloading a ~380KB HTML page that
    // will fail to match dictionary entries.
    let word_count = q.split_whitespace().count();
    let has_cjk = q
        .chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3040}'..='\u{30FF}').contains(&c));
    let has_sent_punct = q
        .chars()
        .any(|c| matches!(c, '。' | '！' | '？' | '，' | '；' | '\n' | '\r'));
    if word_count > 4 || q.chars().count() > 48 || has_sent_punct || (has_cjk && q.chars().count() > 10) {
        let mut fb = super::bing::translate(http, endpoint, q, from_lang, to_lang).await;
        fb.service_id = "bing_dict".into();
        return fb;
    }

    let pref = super::bing::normalize_host_pref(endpoint);
    let hosts = super::bing::resolve_hosts(endpoint, super::bing::HOST_CN);
    let is_auto = pref.is_empty();

    let mut html_opt: Option<String> = None;
    let mut last_err = String::new();

    for (idx, &host) in hosts.iter().enumerate() {
        // Use a single unified timeout covering both headers and full body download.
        // In auto mode, fail over quickly (8s) from the first host to the alternate host (12s).
        let attempt_timeout = if is_auto && idx == 0 {
            Duration::from_secs(8)
        } else {
            Duration::from_secs(12)
        };
        let url = format!("https://{host}/dict/search");
        let fetch_fut = async {
            let resp = http
                .get(&url)
                .timeout(attempt_timeout)
                .query(&[("q", q), ("mkt", "zh-CN"), ("setLang", "zh")])
                .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
                .header("Cookie", "_EDGE_S=mkt=zh-cn; _EDGE_V=1")
                .header(
                    "User-Agent",
                    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
                )
                .send()
                .await
                .map_err(|e| {
                    if e.is_timeout() {
                        format!("{host} 请求超时")
                    } else {
                        format!("{host}: {e}")
                    }
                })?;

            if !resp.status().is_success() {
                return Err(format!("{host} HTTP {}", resp.status()));
            }
            let resolved_host = resp.url().host_str().unwrap_or(host).to_string();
            let body = resp.text().await.map_err(|e| {
                if e.is_timeout() {
                    format!("{host} 响应体读取超时")
                } else {
                    format!("{host}: {e}")
                }
            })?;
            Ok((resolved_host, body))
        };

        match tokio::time::timeout(attempt_timeout + Duration::from_secs(1), fetch_fut).await {
            Ok(Ok((resolved_host, body))) => {
                if is_auto {
                    super::bing::note_working_host(&resolved_host);
                }
                html_opt = Some(body);
                break;
            }
            Ok(Err(e)) => {
                last_err = e;
            }
            Err(_) => {
                last_err = format!("{host} 响应超时");
            }
        }
    }

    let html = match html_opt {
        Some(h) => h,
        None => {
            res.error = Some(if pref.is_empty() {
                format!("Bing 词典请求失败（{last_err}）")
            } else {
                format!("Bing 词典请求失败（{last_err}，可在设置中切换线路域名）")
            });
            return res;
        }
    };

    parse_dict_html(&html, &mut res);

    if res.parts.is_empty() && res.translated_text.is_empty() {
        // Fallback to Bing Translator when Bing Dict has no dictionary entry or was redirected
        let mut fb = super::bing::translate(http, endpoint, q, from_lang, to_lang).await;
        if fb.error.is_none() && !fb.translated_text.is_empty() {
            fb.service_id = "bing_dict".into();
            return fb;
        }
        res.error = Some("Bing 词典未收录该词条".into());
    }
    res
}

fn parse_dict_html(html: &str, res: &mut TranslationResult) {
    // 1. Phonetics (US / UK)
    if let Some(c) = PR_US_RE.captures(html) {
        let txt = clean_phonetic_text(&c[1]);
        if !txt.is_empty() {
            res.phonetics.push(Phonetic {
                text: txt,
                accent: "US".into(),
                audio_url: String::new(),
            });
        }
    }
    if let Some(c) = PR_UK_RE.captures(html) {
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
    let mut lines: Vec<String> = Vec::new();
    for cap in POS_DEF_RE.captures_iter(html).take(8) {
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
    if let Some(block) = IF_RE.captures(html) {
        for item in EX_ITEM_RE.captures_iter(&block[1]) {
            let name = strip_html(&item[1]).trim_end_matches(&['：', ':'][..]).to_string();
            let val = strip_html(&item[2]);
            if !name.is_empty() && !val.is_empty() {
                res.exchanges.push(WordExchange { name, value: val });
            }
        }
    }

    // 4. Bilingual examples (div class="se_li")
    for cap in EX_RE.captures_iter(html).take(3) {
        let src = strip_html(&cap[1]);
        let tgt = strip_html(&cap[2]);
        if !src.is_empty() {
            res.examples.push(ExampleSentence {
                source: src,
                target: tgt,
            });
        }
    }

    if !lines.is_empty() {
        res.translated_text = lines.join("\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dict_html_extracts_fields() {
        let sample = r##"
            <div class="hd_prUS b_primtxt">美&#160;[hə&#39;loʊ]</div>
            <div class="hd_pr b_primtxt">英&#160;[hə&#39;ləʊ]</div>
            <ul>
                <li><span class="pos">int.</span><span class="def b_regtxt"><span>你好；喂</span></span></li>
                <li><span class="pos">n.</span><span class="def b_regtxt"><span>招呼；问候</span></span></li>
            </ul>
            <div class="hd_if"><span>复数：</span><a href="#">hellos</a></div>
            <div class="sen_en b_regtxt">Hello, world!</div>
            <div class="sen_cn b_regtxt">你好，世界！</div>
        "##;
        let mut res = empty_result("bing_dict", "hello", "zh-CN");
        parse_dict_html(sample, &mut res);
        assert_eq!(res.phonetics.len(), 2);
        assert_eq!(res.phonetics[0].accent, "US");
        assert_eq!(res.phonetics[0].text, "[hə'loʊ]");
        assert_eq!(res.parts.len(), 2);
        assert_eq!(res.parts[0].pos, "int.");
        assert_eq!(res.parts[0].means, vec!["你好；喂"]);
        assert_eq!(res.exchanges.len(), 1);
        assert_eq!(res.exchanges[0].value, "hellos");
        assert_eq!(res.examples.len(), 1);
        assert_eq!(res.examples[0].source, "Hello, world!");
        assert!(res.translated_text.contains("int. 你好；喂"));
    }
}
