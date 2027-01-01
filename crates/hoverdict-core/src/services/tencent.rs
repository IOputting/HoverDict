//! Tencent Cloud Machine Translation (腾讯翻译君) via TC3-HMAC-SHA256 (`SecretId:SecretKey`).

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::config::ServiceConfig;

use super::{empty_result, sanitize_reqwest_error, TranslationResult};

pub const DEFAULT_ENDPOINT: &str = "https://tmt.tencentcloudapi.com/";
const HOST: &str = "tmt.tencentcloudapi.com";
const SERVICE: &str = "tmt";

fn map_lang(code: &str) -> &'static str {
    match code {
        "auto" => "auto",
        "zh-CN" | "zh" => "zh",
        "zh-TW" => "zh-TW",
        "en" => "en",
        "ja" => "ja",
        "ko" => "ko",
        "fr" => "fr",
        "de" => "de",
        "es" => "es",
        "ru" => "ru",
        "pt" => "pt",
        "it" => "it",
        "ar" => "ar",
        "th" => "th",
        "vi" => "vi",
        _ => "auto",
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Convert Unix timestamp (seconds) into UTC `YYYY-MM-DD` (Howard Hinnant's civil algorithm).
pub(crate) fn utc_date_from_epoch(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

pub(crate) fn build_tc3_authorization(
    secret_id: &str,
    secret_key: &str,
    timestamp: i64,
    payload: &str,
) -> String {
    let date = utc_date_from_epoch(timestamp);
    let hashed_payload = sha256_hex(payload.as_bytes());
    let canonical = format!(
        "POST\n/\n\ncontent-type:application/json; charset=utf-8\nhost:{HOST}\n\ncontent-type;host\n{hashed_payload}"
    );
    let scope = format!("{date}/{SERVICE}/tc3_request");
    let string_to_sign = format!(
        "TC3-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
        sha256_hex(canonical.as_bytes())
    );
    let k_date = hmac_sha256(format!("TC3{secret_key}").as_bytes(), date.as_bytes());
    let k_service = hmac_sha256(&k_date, SERVICE.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"tc3_request");
    let sig_bytes = hmac_sha256(&k_signing, string_to_sign.as_bytes());
    let mut sig = String::with_capacity(64);
    for b in sig_bytes {
        use std::fmt::Write;
        let _ = write!(&mut sig, "{b:02x}");
    }
    format!(
        "TC3-HMAC-SHA256 Credential={secret_id}/{scope}, SignedHeaders=content-type;host, Signature={sig}"
    )
}

pub async fn translate(
    http: &reqwest::Client,
    cfg: &ServiceConfig,
    text: &str,
    from_lang: &str,
    to_lang: &str,
) -> TranslationResult {
    let mut res = empty_result("tencent", text, to_lang);
    let Some((secret_id, secret_key)) = cfg.api_key.trim().split_once(':') else {
        res.error = Some("请在密钥栏按「SecretId:SecretKey」格式填写腾讯云凭据".into());
        return res;
    };
    let (secret_id, secret_key) = (secret_id.trim(), secret_key.trim());
    if secret_id.is_empty() || secret_key.is_empty() {
        res.error = Some("腾讯翻译君 SecretId 或 SecretKey 为空".into());
        return res;
    }

    let endpoint = if cfg.endpoint.trim().is_empty() {
        DEFAULT_ENDPOINT
    } else {
        cfg.endpoint.trim()
    };
    let target = match map_lang(to_lang) {
        "auto" => "zh",
        other => other,
    };
    let payload = json!({
        "SourceText": text,
        "Source": map_lang(from_lang),
        "Target": target,
        "ProjectId": 0
    })
    .to_string();

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let auth = build_tc3_authorization(secret_id, secret_key, ts, &payload);

    let resp = match http
        .post(endpoint)
        .header("Content-Type", "application/json; charset=utf-8")
        .header("Host", HOST)
        .header("X-TC-Action", "TextTranslate")
        .header("X-TC-Version", "2018-03-21")
        .header("X-TC-Region", "ap-beijing")
        .header("X-TC-Timestamp", ts.to_string())
        .header("Authorization", auth)
        .body(payload)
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

    let val: Value = match super::read_bounded_json(resp, super::MAX_JSON_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => {
            res.error = Some(format!("解析腾讯返回失败: {e}"));
            return res;
        }
    };

    if let Some(msg) = val.pointer("/Response/Error/Message").and_then(Value::as_str) {
        res.error = Some(msg.to_string());
        return res;
    }
    if let Some(dst) = val.pointer("/Response/TargetText").and_then(Value::as_str) {
        res.translated_text = dst.trim().to_string();
    }
    if let Some(src) = val.pointer("/Response/Source").and_then(Value::as_str) {
        res.detected_lang = src.to_string();
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_date_and_tc3_auth_format_correctly() {
        assert_eq!(utc_date_from_epoch(0), "1970-01-01");
        assert_eq!(utc_date_from_epoch(1735689600), "2025-01-01");
        let auth = build_tc3_authorization("AKIDtest", "KEYtest", 1735689600, r#"{"a":1}"#);
        assert!(auth.starts_with("TC3-HMAC-SHA256 Credential=AKIDtest/2025-01-01/tmt/tc3_request,"));
        assert!(auth.contains("Signature="));
    }
}
