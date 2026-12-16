//! At-rest protection for user API keys stored in `config.json`.
//!
//! - On Windows, API keys are encrypted with Win32 DPAPI (`CryptProtectData`, tied to the
//!   current Windows user account, zero UI prompts) and stored as `enc:dpapi:<base64>`.
//! - On Unix (Linux / macOS), `config.json` is created atomically with `0o600` permissions
//!   before writing; legacy plaintext keys remain seamlessly readable on all platforms.
//! - If an encrypted token fails to decrypt (e.g. config copied from another Windows user),
//!   its raw ciphertext is preserved in memory so unrelated config saves never silently wipe it.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

#[cfg(any(target_os = "windows", test))]
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

#[cfg(any(target_os = "windows", test))]
const DPAPI_PREFIX: &str = "enc:dpapi:";

static UNDECRYPTABLE_KEYS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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

/// Returns the name of the active at-rest secret storage backend on this platform.
pub fn storage_backend_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "dpapi"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "plaintext_0600"
    }
}

/// Returns sorted service IDs whose persisted API keys failed to decrypt on load.
pub fn undecryptable_service_ids() -> Vec<String> {
    let mut ids: Vec<String> = UNDECRYPTABLE_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    ids.sort();
    ids
}

/// Explicitly discards any preserved undecryptable ciphertext for `service_id`,
/// allowing a subsequent empty save to wipe the persisted key.
pub fn clear_undecryptable(service_id: &str) {
    UNDECRYPTABLE_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(service_id);
}

/// Protect a service API key before writing it to `config.json`.
/// If `plain` is empty and a previously undecryptable token was preserved for `service_id`,
/// returns that preserved token instead of wiping it from disk.
pub fn protect_secret_for(service_id: &str, plain: &str) -> String {
    if plain.is_empty() {
        if let Some(preserved) = UNDECRYPTABLE_KEYS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(service_id)
            .cloned()
        {
            return preserved;
        }
        return String::new();
    }
    UNDECRYPTABLE_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(service_id);
    protect_secret(plain)
}

/// Recover a service API key after loading it from `config.json`.
/// On Windows, if DPAPI decryption fails, preserves the raw ciphertext in `UNDECRYPTABLE_KEYS`
/// so subsequent unrelated config saves do not overwrite the encrypted key with `""`.
pub fn unprotect_secret_for(service_id: &str, stored: &str) -> String {
    if stored.is_empty() {
        UNDECRYPTABLE_KEYS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(service_id);
        return String::new();
    }
    #[cfg(target_os = "windows")]
    if let Some(b64) = stored.strip_prefix(DPAPI_PREFIX) {
        if let Ok(cipher) = B64.decode(b64.trim()) {
            if let Some(plain) = win_dpapi::decrypt(&cipher) {
                if let Ok(s) = String::from_utf8(plain) {
                    UNDECRYPTABLE_KEYS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(service_id);
                    return s;
                }
            }
        }
        crate::core::log::warn(
            "config",
            &format!(
                "failed to decrypt DPAPI-protected API key for service `{service_id}` (preserving ciphertext on disk)"
            ),
        );
        UNDECRYPTABLE_KEYS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(service_id.to_string(), stored.to_string());
        return String::new();
    }
    UNDECRYPTABLE_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(service_id);
    stored.to_string()
}

/// Protect a raw secret string (Windows DPAPI; passthrough on Unix).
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
            return format!("{DPAPI_PREFIX}{}", B64.encode(&cipher));
        }
        crate::core::log::warn(
            "config",
            "Windows DPAPI CryptProtectData failed; falling back to plaintext API key storage",
        );
    }
    plain.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert_undecryptable_for_test(sid: &str, token: &str) {
        UNDECRYPTABLE_KEYS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(sid.to_string(), token.to_string());
    }

    #[test]
    fn base64_rejects_malformed_padding() {
        assert!(B64.decode("ab==cd==").is_err());
        assert!(B64.decode("abc").is_err());
        assert_eq!(B64.decode(B64.encode(b"sk-test-key")).unwrap(), b"sk-test-key");
    }

    #[test]
    fn unprotect_passes_through_plaintext_and_empty() {
        assert_eq!(protect_secret(""), "");
        assert_eq!(unprotect_secret_for("openai", ""), "");
        assert_eq!(
            unprotect_secret_for("openai", "sk-legacy-plain"),
            "sk-legacy-plain"
        );
    }

    #[test]
    fn preserved_undecryptable_token_survives_empty_save_and_clears_on_new_key() {
        let sid = "test_preserve_svc";
        let fake_cipher = format!("{DPAPI_PREFIX}not-valid-base64!!!");
        insert_undecryptable_for_test(sid, &fake_cipher);

        assert!(undecryptable_service_ids().iter().any(|x| x == sid));

        // Saving while in-memory key is empty preserves the original encrypted token
        assert_eq!(protect_secret_for(sid, ""), fake_cipher);

        // Saving a brand-new key replaces it and clears the preserved entry
        let updated = protect_secret_for(sid, "sk-new-key");
        assert!(!updated.is_empty());
        assert_ne!(updated, fake_cipher);
        assert!(!undecryptable_service_ids().iter().any(|x| x == sid));
        assert_eq!(protect_secret_for(sid, ""), "");
    }

    #[test]
    fn explicit_clear_removes_preserved_undecryptable_token() {
        let sid = "test_explicit_clear_svc";
        let fake_cipher = format!("{DPAPI_PREFIX}corrupt-blob");
        insert_undecryptable_for_test(sid, &fake_cipher);

        // Unrelated empty save still preserves ciphertext
        assert_eq!(protect_secret_for(sid, ""), fake_cipher);

        // Explicit user clear drops the preserved ciphertext so saving writes ""
        clear_undecryptable(sid);
        assert!(!undecryptable_service_ids().iter().any(|x| x == sid));
        assert_eq!(protect_secret_for(sid, ""), "");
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
        assert_eq!(unprotect_secret_for("dpapi_test", &protected), raw);

        // Corrupt DPAPI token returns empty in memory but preserves ciphertext on save
        let bad = format!("{DPAPI_PREFIX}AAAA");
        assert_eq!(unprotect_secret_for("dpapi_corrupt", &bad), "");
        assert_eq!(protect_secret_for("dpapi_corrupt", ""), bad);
        // Clean up global state
        let _ = protect_secret_for("dpapi_corrupt", "sk-reset");
    }
}
