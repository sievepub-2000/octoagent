//! OS credential store access (Windows Credential Manager / macOS Keychain).
//!
//! API keys never appear in `settings.toml`; they live here under the
//! service name "OctoAgent" with account names like `llm/<profile_id>`.

use keyring::Entry;

use crate::error::ConfigError;

/// Service name used for every entry in the OS credential store.
const SERVICE: &str = "OctoAgent";

/// Namespaced handle over the platform credential store.
pub struct Secrets;

impl Secrets {
    /// Look up a secret. `Ok(None)` when no entry exists for `account`.
    pub fn get(account: &str) -> Result<Option<String>, ConfigError> {
        let entry = Self::entry(account)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(ConfigError::Keyring(e.to_string())),
        }
    }

    /// Create or replace the secret stored under `account`.
    pub fn set(account: &str, secret: &str) -> Result<(), ConfigError> {
        let entry = Self::entry(account)?;
        entry
            .set_password(secret)
            .map_err(|e| ConfigError::Keyring(e.to_string()))
    }

    /// Delete the entry; deleting a missing entry is not an error.
    pub fn delete(account: &str) -> Result<(), ConfigError> {
        let entry = Self::entry(account)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(ConfigError::Keyring(e.to_string())),
        }
    }

    /// Account name that holds the API key of an LLM profile.
    pub fn llm_account(profile_id: &str) -> String {
        format!("llm/{profile_id}")
    }

    fn entry(account: &str) -> Result<Entry, ConfigError> {
        Entry::new(SERVICE, account).map_err(|e| ConfigError::Keyring(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_core::error::HasErrorCode;

    #[test]
    fn llm_account_has_expected_format() {
        assert_eq!(Secrets::llm_account("openai-main"), "llm/openai-main");
    }

    #[test]
    fn keyring_error_maps_to_sec_code() {
        let e = ConfigError::Keyring("boom".into());
        assert_eq!(e.code().to_string(), "OA-SEC-0101");
    }

    /// Requires a real system credential store; run with `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs the real OS credential store"]
    fn set_get_delete_round_trip() {
        let account = format!("llm/test-{}", std::process::id());
        Secrets::delete(&account).expect("pre-clean delete should succeed");
        assert!(Secrets::get(&account).expect("get should succeed").is_none());

        Secrets::set(&account, "sk-test-123").expect("set should succeed");
        assert_eq!(
            Secrets::get(&account).expect("get should succeed").as_deref(),
            Some("sk-test-123")
        );

        Secrets::set(&account, "sk-test-456").expect("overwrite should succeed");
        assert_eq!(
            Secrets::get(&account).expect("get should succeed").as_deref(),
            Some("sk-test-456")
        );

        Secrets::delete(&account).expect("delete should succeed");
        assert!(Secrets::get(&account).expect("get should succeed").is_none());
        // Deleting again must still be Ok.
        Secrets::delete(&account).expect("delete of missing entry should be Ok");
    }
}
