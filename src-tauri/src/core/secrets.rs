//! At-rest protection for user API keys stored in `config.json`.
//!
//! - On Windows, API keys are encrypted with Win32 DPAPI (`CryptProtectData`, tied to the
//!   current Windows user account, zero UI prompts) and stored as `enc:dpapi:<base64>`.
//! - On Unix (Linux / macOS), `config.json` is created atomically with `0o600` permissions
//!   before writing; legacy plaintext keys remain seamlessly readable on all platforms.

#[cfg(target_os = "windows")]
const DPAPI_PREFIX: &str = "enc:dpapi:";

#[cfg(any(target_os = "windows", test))]
fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if (bytes.len() & 3) != 0 {
        return None;
    }
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let v0 = val(chunk[0])?;
        let v1 = val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if pad2 && !pad3 {
            return None;
        }
        let v2 = if pad2 { 0 } else { val(chunk[2])? };
        let v3 = if pad3 { 0 } else { val(chunk[3])? };
        let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out.push(((n >> 16) & 0xFF) as u8);
        if !pad2 {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if !pad3 {
            out.push((n & 0xFF) as u8);
        }
    }
    Some(out)
}

#[cfg(target_os = "windows")]
mod win_dpapi {
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;

        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    pub fn encrypt(plain: &[u8]) -> Option<Vec<u8>> {
        let in_blob = DataBlob {
            cb_data: u32::try_from(plain.len()).ok()?,
            pb_data: plain.as_ptr() as *mut u8,
        };
        let mut out_blob = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        // SAFETY: `in_blob` points to the live `plain` slice for the duration of the call;
        // on success Windows allocates `out_blob.pb_data` with `LocalAlloc`, which we copy
        // and immediately release via `LocalFree`.
        unsafe {
            if CryptProtectData(
                &in_blob,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            ) == 0
            {
                return None;
            }
            let slice = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize);
            let res = slice.to_vec();
            LocalFree(out_blob.pb_data as *mut c_void);
            Some(res)
        }
    }

    pub fn decrypt(cipher: &[u8]) -> Option<Vec<u8>> {
        let in_blob = DataBlob {
            cb_data: u32::try_from(cipher.len()).ok()?,
            pb_data: cipher.as_ptr() as *mut u8,
        };
        let mut out_blob = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        // SAFETY: `in_blob` points to the live `cipher` slice; on success `out_blob.pb_data`
        // is allocated by DPAPI and freed immediately after copying out.
        unsafe {
            if CryptUnprotectData(
                &in_blob,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            ) == 0
            {
                return None;
            }
            let slice = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize);
            let res = slice.to_vec();
            LocalFree(out_blob.pb_data as *mut c_void);
            Some(res)
        }
    }
}

/// Protect a secret before writing it to `config.json`.
pub fn protect_secret(plain: &str) -> String {
    if plain.is_empty() {
        return String::new();
    }
    #[cfg(target_os = "windows")]
    {
        if plain.starts_with(DPAPI_PREFIX) {
            return plain.to_string();
        }
        if let Some(cipher) = win_dpapi::encrypt(plain.as_bytes()) {
            return format!("{DPAPI_PREFIX}{}", b64_encode(&cipher));
        }
    }
    plain.to_string()
}

/// Recover a secret after loading it from `config.json`.
pub fn unprotect_secret(stored: &str) -> String {
    if stored.is_empty() {
        return String::new();
    }
    #[cfg(target_os = "windows")]
    if let Some(b64) = stored.strip_prefix(DPAPI_PREFIX) {
        if let Some(cipher) = b64_decode(b64) {
            if let Some(plain) = win_dpapi::decrypt(&cipher) {
                if let Ok(s) = String::from_utf8(plain) {
                    return s;
                }
            }
        }
        crate::core::log::warn(
            "config",
            "failed to decrypt DPAPI-protected API key (possibly copied from another Windows user)",
        );
        return String::new();
    }
    stored.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip_all_padding_cases() {
        for sample in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            b"sk-test-1234567890-!@#$%",
        ] {
            let enc = b64_encode(sample);
            let dec = b64_decode(&enc).expect("valid base64");
            assert_eq!(dec.as_slice(), sample);
        }
        assert!(b64_decode("abc").is_none());
        assert!(b64_decode("a=bc").is_none());
    }

    #[test]
    fn unprotect_passes_through_plaintext_and_empty() {
        assert_eq!(protect_secret(""), "");
        assert_eq!(unprotect_secret(""), "");
        assert_eq!(unprotect_secret("sk-legacy-plain"), "sk-legacy-plain");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_dpapi_roundtrip_encrypts_and_decrypts() {
        let raw = "sk-hoverdict-dpapi-test-key-42";
        let protected = protect_secret(raw);
        assert!(protected.starts_with(DPAPI_PREFIX));
        assert!(!protected.contains(raw));
        // Re-protecting an already-protected token is idempotent
        assert_eq!(protect_secret(&protected), protected);
        assert_eq!(unprotect_secret(&protected), raw);
    }
}
