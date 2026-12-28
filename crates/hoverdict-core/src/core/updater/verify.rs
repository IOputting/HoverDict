use minisign_verify::{PublicKey, Signature};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

/// Ed25519 minisign public key compiled into HoverDict for verifying GitHub Release `SHA256SUMS.txt.minisig`.
pub(super) const RELEASE_PUBLIC_KEY: &str =
    "RWQJBRmCOb1uX8bnluf/YWxPnx6ruYnZZyZfibbZSJ+9FA57INFmWwVs";

pub(super) fn verify_minisign(data: &[u8], sig_text: &str) -> Result<(), String> {
    let pk = PublicKey::from_base64(RELEASE_PUBLIC_KEY)
        .map_err(|e| format!("内置发布公钥无效: {e}"))?;
    let sig = Signature::decode(sig_text).map_err(|e| format!("签名文件格式无效: {e}"))?;
    pk.verify(data, &sig, false)
        .map_err(|e| format!("发布签名验证失败: {e}"))
}

pub fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

pub fn is_same_version(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l == c,
        _ => false,
    }
}

/// Parse an RFC 3339 / ISO-8601 UTC timestamp like `2026-12-06T13:16:35Z` into Unix seconds.
pub fn parse_iso8601_utc(s: &str) -> Option<u64> {
    let clean = s.trim().strip_suffix('Z')?;
    let (date, time) = clean.split_once('T')?;
    let mut dp = date.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: i64 = dp.next()?.parse().ok()?;
    let day: i64 = dp.next()?.parse().ok()?;
    let mut tp = time.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let min: i64 = tp.next()?.parse().ok()?;
    let sec: i64 = tp.next()?.split('.').next()?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    // Howard Hinnant's civil_from_days inverse (days since 1970-01-01)
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hour * 3600 + min * 60 + sec;
    u64::try_from(secs).ok()
}

pub(super) fn short_sha(s: &str) -> &str {
    let t = s.trim();
    &t[..t.len().min(7)]
}

/// Compute lowercase hex SHA-256 digest using the audited `sha2` crate.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest.as_slice() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(super) fn find_expected_sha256(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(file) = parts.next() else { continue };
        let clean_file = file.trim_start_matches('*');
        let base = clean_file.rsplit(['/', '\\']).next().unwrap_or(clean_file);
        if base == asset_name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub(super) fn extract_tag_from_release_url(url: &str) -> Option<String> {
    let idx = url.find("/releases/tag/")?;
    let rest = &url[idx + "/releases/tag/".len()..];
    let tag = rest.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

pub(super) fn is_allowed_update_url(u: &str) -> bool {
    url::Url::parse(u)
        .ok()
        .map(|p| {
            p.scheme() == "https"
                && matches!(
                    p.host_str(),
                    Some(
                        "github.com"
                            | "objects.githubusercontent.com"
                            | "release-assets.githubusercontent.com"
                    )
                )
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_comparison() {
        assert_eq!(parse_version("v0.1.15"), Some((0, 1, 15)));
        assert_eq!(parse_version("0.1.14"), Some((0, 1, 14)));
        assert!(is_newer("v0.1.16", "0.1.15"));
        assert!(is_newer("0.2.0", "0.1.15"));
        assert!(!is_newer("v0.1.15", "0.1.15"));
        assert!(is_same_version("v0.1.15", "0.1.15"));
        assert!(!is_newer("0.1.14", "0.1.15"));
    }

    #[test]
    fn test_parse_iso8601_utc() {
        assert_eq!(parse_iso8601_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_utc("2026-12-06T13:16:35Z"), Some(1796562995));
        assert_eq!(parse_iso8601_utc("invalid"), None);
    }

    #[test]
    fn test_sha256_nist_vectors_and_sums_parse() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  HoverDict-windows-x86_64.zip\n";
        assert_eq!(
            find_expected_sha256(sums, "HoverDict-windows-x86_64.zip").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn test_extract_tag_from_release_url() {
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/IOputting/HoverDict/releases/tag/v0.1.34"
            )
            .as_deref(),
            Some("v0.1.34")
        );
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/IOputting/HoverDict/releases/tag/v0.2.0?foo=1"
            )
            .as_deref(),
            Some("v0.2.0")
        );
        assert_eq!(
            extract_tag_from_release_url("https://github.com/IOputting/HoverDict/releases"),
            None
        );
    }

    #[test]
    fn test_allowed_update_url_and_sha256_variants() {
        assert!(is_allowed_update_url(
            "https://github.com/IOputting/HoverDict/releases/download/v0.1.49/HoverDict-linux-x86_64.tar.gz"
        ));
        assert!(is_allowed_update_url(
            "https://objects.githubusercontent.com/github-production-release-asset-123"
        ));
        assert!(is_allowed_update_url(
            "https://release-assets.githubusercontent.com/some-asset"
        ));
        assert!(!is_allowed_update_url(
            "http://github.com/IOputting/HoverDict/releases/download/v0.1.49/a.tar.gz"
        ));
        assert!(!is_allowed_update_url(
            "https://github.com.evil.example/HoverDict.tar.gz"
        ));
        assert!(!is_allowed_update_url("file:///tmp/hoverdict"));

        let sums = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD *dist/HoverDict-macos-arm64.tar.gz\n";
        assert_eq!(
            find_expected_sha256(sums, "HoverDict-macos-arm64.tar.gz").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(find_expected_sha256(sums, "nonexistent.tar.gz"), None);
    }

    #[test]
    fn test_minisign_verify_valid_and_tampered() {
        let sig = concat!(
            "untrusted comment: signature from minisign secret key\n",
            "RUQJBRmCOb1uXwhGoHIRFm/4RaUvp9nuH8iBGcOVZgE+pfyYGV9j5YAV+0AbaVjciSQmglqMYEVX4q/oK8AeVaVXgld2NhKs6wA=\n",
            "trusted comment: timestamp:1797405136\tfile:sample.txt\thashed\n",
            "EH3I6A69/7mBi3T2k4gkRS8GjMZZ3KXPomaVqDMSZ/uVjk7ZJmJjc+8iFb/nV2wIzJ3WBry6tLgypw4+zss3Dw==\n"
        );
        assert!(verify_minisign(b"hoverdict-minisign-test\n", sig).is_ok());
        assert!(verify_minisign(b"hoverdict-minisign-tampered\n", sig).is_err());
        assert!(verify_minisign(b"hoverdict-minisign-test\n", "invalid-sig").is_err());
    }
}
