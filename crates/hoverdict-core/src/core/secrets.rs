//! At-rest protection for user API keys stored in `config.json`.
//!
//! - On Windows, API keys are encrypted with Win32 DPAPI (`CryptProtectData`, tied to the
//!   current Windows user account, zero UI prompts) and stored as `enc:dpapi:<base64>`.
//! - On Unix (Linux Secret Service / macOS Keychain), API keys are stored in the OS keyring
//!   and referenced in `config.json` as `keyring:<service_id>`. When no OS keyring daemon is
//!   available (e.g. headless Linux), storage gracefully falls back to `0o600` plaintext in
//!   `config.json` and reports `plaintext_0600` to the UI.
//! - If an encrypted/keyring token fails to recover (e.g. config copied from another user or
//!   deleted keyring entry), its raw reference is preserved in memory so unrelated config saves
//!   never silently wipe it, while the UI offers an explicit clear action.

use std::collections::HashMap;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

#[cfg(any(target_os = "windows", test))]
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

#[cfg(any(target_os = "windows", test))]
const DPAPI_PREFIX: &str = "enc:dpapi:";

#[cfg(unix)]
const KEYRING_PREFIX: &str = "keyring:";

#[cfg(unix)]
const KEYRING_SERVICE: &str = "HoverDict";

#[cfg(unix)]
static KEYRING_FALLBACK_ACTIVE: AtomicBool = AtomicBool::new(false);

static UNDECRYPTABLE_KEYS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Delete only references from the current installation. Never decrypt keys here.
#[cfg(unix)]
pub fn purge_referenced_credentials(path: &std::path::Path) -> Result<(), String> {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other.map_err(|e| e.to_string())?,
    };
    let cfg: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    for (id, service) in cfg["services"].as_object().ok_or("invalid service list")? {
        let Some(account) = service["api_key"].as_str().and_then(|s| s.strip_prefix(KEYRING_PREFIX)) else { continue };
        if id.is_empty() || (!account.is_empty() && account != id) {
            return Err("unexpected keyring account".into());
        }
        match keyring::Entry::new(KEYRING_SERVICE, id).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

#[cfg(unix)]
mod unix_keyring {
    use super::{KEYRING_FALLBACK_ACTIVE, KEYRING_SERVICE};
    use std::sync::atomic::Ordering;

    pub fn set(service_id: &str, plain: &str) -> Result<(), keyring::Error> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, service_id)?;
        let res = entry.set_password(plain);
        KEYRING_FALLBACK_ACTIVE.store(res.is_err(), Ordering::Relaxed);
        res
    }

    pub fn get(service_id: &str) -> Result<String, keyring::Error> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, service_id)?;
        let res = entry.get_password();
        if matches!(
            res,
            Err(keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_))
        ) {
            KEYRING_FALLBACK_ACTIVE.store(true, Ordering::Relaxed);
        } else if res.is_ok() {
            KEYRING_FALLBACK_ACTIVE.store(false, Ordering::Relaxed);
        }
        res
    }

    pub fn delete(service_id: &str) {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, service_id) {
            let _ = entry.delete_credential();
        }
    }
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

/// Returns the name of the active at-rest secret storage backend on this platform.
pub fn storage_backend_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "dpapi"
    }
    #[cfg(unix)]
    {
        if KEYRING_FALLBACK_ACTIVE.load(Ordering::Relaxed) {
            "plaintext_0600"
        } else {
            "keyring"
        }
    }
}

/// Returns true if a non-empty persisted key string is legacy plaintext that should be migrated
/// into the platform's protected storage backend.
pub fn needs_migration(stored: &str) -> bool {
    if stored.is_empty() {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        !stored.starts_with(DPAPI_PREFIX)
    }
    #[cfg(unix)]
    {
        !stored.starts_with(KEYRING_PREFIX) && !stored.starts_with("enc:dpapi:")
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
    #[cfg(unix)]
    unix_keyring::delete(service_id);
}

/// Protect a service API key before writing it to `config.json`.
/// If `plain` is empty and a previously undecryptable token was preserved for `service_id`,
/// returns that preserved token instead of wiping it from disk.
pub fn protect_secret_for(service_id: &str, plain: &str) -> std::io::Result<String> {
    // A protection failure must leave the preserved token and file unchanged.
    #[cfg(target_os = "windows")]
    let encrypted = protect_secret(plain)?;
    let materialize = || {
    if plain.is_empty() {
        if let Some(preserved) = UNDECRYPTABLE_KEYS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(service_id)
            .cloned()
        {
            return preserved;
        }
        #[cfg(unix)]
        unix_keyring::delete(service_id);
        return String::new();
    }
    UNDECRYPTABLE_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(service_id);
    #[cfg(unix)]
    {
        if plain.starts_with(KEYRING_PREFIX) {
            return plain.to_string();
        }
        match unix_keyring::set(service_id, plain) {
            Ok(()) => format!("{KEYRING_PREFIX}{service_id}"),
            Err(e) => {
                crate::core::log::warn(
                    "config",
                    &format!(
                        "OS keyring unavailable for service `{service_id}` ({e}); falling back to 0600 plaintext"
                    ),
                );
                plain.to_string()
            }
        }
    }
    #[cfg(not(unix))]
    encrypted
    };
    Ok(materialize())
}

/// Recover a service API key after loading it from `config.json`.
/// If decryption or keyring lookup fails, preserves the raw reference in `UNDECRYPTABLE_KEYS`
/// so subsequent unrelated config saves do not overwrite it with `""`.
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
    #[cfg(unix)]
    if let Some(account) = stored.strip_prefix(KEYRING_PREFIX) {
        let acct = if account.is_empty() {
            service_id
        } else {
            account
        };
        match unix_keyring::get(acct) {
            Ok(secret) => {
                UNDECRYPTABLE_KEYS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(service_id);
                return secret;
            }
            Err(e) => {
                crate::core::log::warn(
                    "config",
                    &format!(
                        "failed to read OS keyring entry for service `{service_id}` ({e}); preserving reference on disk"
                    ),
                );
                UNDECRYPTABLE_KEYS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(service_id.to_string(), stored.to_string());
                return String::new();
            }
        }
    }
    UNDECRYPTABLE_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(service_id);
    stored.to_string()
}

/// Values in a live ServiceConfig are plaintext, even if a user happens to
/// enter a value beginning with the serialized DPAPI marker.
#[cfg(any(target_os = "windows", test))]
pub fn protect_secret(plain: &str) -> std::io::Result<String> {
    if plain.is_empty() { return Ok(String::new()) }
    #[cfg(target_os = "windows")]
    { encrypt_checked(plain, win_dpapi::encrypt) }
    #[cfg(not(target_os = "windows"))]
    { Ok(plain.to_owned()) }
}

#[cfg(target_os = "windows")]
fn encrypt_checked(plain: &str, encrypt: impl FnOnce(&[u8]) -> Option<Vec<u8>>)
    -> std::io::Result<String>
{
    let bytes = encrypt(plain.as_bytes()).filter(|c| !c.is_empty())
        .ok_or_else(|| std::io::Error::other("Windows DPAPI 保护失败，未保存设置，请重试"))?;
    Ok(format!("{DPAPI_PREFIX}{}", B64.encode(bytes)))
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
        assert_eq!(protect_secret("").unwrap(), "");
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
        assert_eq!(protect_secret_for(sid, "").unwrap(), fake_cipher);

        // Saving a brand-new key replaces it and clears the preserved entry
        let updated = protect_secret_for(sid, "sk-new-key").unwrap();
        assert!(!updated.is_empty());
        assert_ne!(updated, fake_cipher);
        assert!(!undecryptable_service_ids().iter().any(|x| x == sid));
        assert_eq!(protect_secret_for(sid, "").unwrap(), "");
    }

    #[test]
    fn explicit_clear_removes_preserved_undecryptable_token() {
        let sid = "test_explicit_clear_svc";
        let fake_cipher = format!("{DPAPI_PREFIX}corrupt-blob");
        insert_undecryptable_for_test(sid, &fake_cipher);

        // Unrelated empty save still preserves ciphertext
        assert_eq!(protect_secret_for(sid, "").unwrap(), fake_cipher);

        // Explicit user clear drops the preserved ciphertext so saving writes ""
        clear_undecryptable(sid);
        assert!(!undecryptable_service_ids().iter().any(|x| x == sid));
        assert_eq!(protect_secret_for(sid, "").unwrap(), "");
    }

    #[test]
    fn needs_migration_identifies_legacy_plaintext() {
        assert!(!needs_migration(""));
        assert!(needs_migration("sk-legacy-plain"));
        #[cfg(target_os = "windows")]
        assert!(!needs_migration(&format!("{DPAPI_PREFIX}abc")));
        #[cfg(unix)]
        assert!(!needs_migration(&format!("{KEYRING_PREFIX}openai")));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_dpapi_roundtrip_encrypts_and_decrypts() {
        let raw = "sk-hoverdict-dpapi-test-key-42";
        let protected = protect_secret(raw).unwrap();
        assert!(protected.starts_with(DPAPI_PREFIX));
        assert!(!protected.contains(raw));
        let failure = encrypt_checked("sensitive-marker", |_| None).unwrap_err();
        assert!(!failure.to_string().contains("sensitive-marker"));
        assert!(encrypt_checked("enc:dpapi:not-ciphertext", |_| None).is_err());
        assert_eq!(unprotect_secret_for("dpapi_test", &protected), raw);

        // Corrupt DPAPI token returns empty in memory but preserves ciphertext on save
        let bad = format!("{DPAPI_PREFIX}AAAA");
        assert_eq!(unprotect_secret_for("dpapi_corrupt", &bad), "");
        assert_eq!(protect_secret_for("dpapi_corrupt", "").unwrap(), bad);
        // Clean up global state
        let _ = protect_secret_for("dpapi_corrupt", "sk-reset");
    }
}
