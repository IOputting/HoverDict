//! Baidu Fanyi API translation service (`AppID:SecretKey` in `api_key`).

use serde_json::Value;

use crate::core::config::ServiceConfig;

use super::{empty_result, sanitize_reqwest_error, TranslationResult};

pub const DEFAULT_ENDPOINT: &str = "https://fanyi-api.baidu.com/api/trans/vip/translate";

fn map_lang(code: &str) -> &'static str {
    match code {
        "auto" => "auto",
        "zh-CN" | "zh" => "zh",
        "zh-TW" => "cht",
        "en" => "en",
        "ja" => "jp",
        "ko" => "kor",
        "fr" => "fra",
        "de" => "de",
        "es" => "spa",
        "ru" => "ru",
        "pt" => "pt",
        "it" => "it",
        "ar" => "ara",
        "th" => "th",
        "vi" => "vie",
        _ => "auto",
    }
}

/// Compact pure-Rust RFC 1321 MD5 hex digest for Baidu Fanyi request signing.
pub(crate) fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x6745_2301u32,
        0xefcd_ab89u32,
        0x98ba_dcfeu32,
        0x1032_5476u32,
    );
    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            let off = i * 4;
            *w = u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            use std::fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
    }
    out
}

pub async fn translate(
    http: &reqwest::Client,
    cfg: &ServiceConfig,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("baidu", text, to_lang);
    let Some((appid, secret)) = cfg.api_key.trim().split_once(':') else {
        res.error = Some("请在密钥栏按「AppID:密钥」格式填写百度翻译凭据".into());
        return res;
    };
    let (appid, secret) = (appid.trim(), secret.trim());
    if appid.is_empty() || secret.is_empty() {
        res.error = Some("百度翻译 AppID 或密钥为空".into());
        return res;
    }

    let endpoint = if cfg.endpoint.trim().is_empty() {
        DEFAULT_ENDPOINT
    } else {
        cfg.endpoint.trim()
    };
    let salt = uuid::Uuid::new_v4().simple().to_string();
    let sign = md5_hex(format!("{appid}{text}{salt}{secret}").as_bytes());

    let form = [
        ("q", text),
        ("from", map_lang(from_lang)),
        ("to", map_lang(to_lang)),
        ("appid", appid),
        ("salt", salt.as_str()),
        ("sign", sign.as_str()),
    ];

    let resp = match http.post(endpoint).form(&form).send().await {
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

    let val: Value = match super::read_bounded_json(resp, super::MAX_JSON_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => {
            res.error = Some(format!("解析百度返回失败: {e}"));
            return res;
        }
    };

    if let Some(code) = val.get("error_code").and_then(Value::as_str) {
        let msg = val
            .get("error_msg")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        res.error = Some(format!("百度错误 {code}: {msg}"));
        return res;
    }

    if let Some(arr) = val.get("trans_result").and_then(Value::as_array) {
        let lines: Vec<&str> = arr
            .iter()
            .filter_map(|item| item.get("dst").and_then(Value::as_str))
            .collect();
        res.translated_text = lines.join("\n");
    }
    if let Some(from) = val.get("from").and_then(Value::as_str) {
        res.detected_lang = from.to_string();
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"2015063000000001apple143566028812345678"),
            "f89f9594663708c1605f3d736d01d2d4"
        );
    }
}
