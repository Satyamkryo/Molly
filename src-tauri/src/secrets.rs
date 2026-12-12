//! Secret storage: API keys live in the Windows Credential Manager,
//! never in the database, files or logs (Architecture sections 4, 10, 13).
//!
//! Access goes through [`SecretStore`]; tests use the in-memory fake.
//! Error and debug text is built so a secret value can never appear in
//! it: errors describe the failure without the stored value, and debug
//! output lists key names only.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

/// In-memory fake used by tests. Holds secrets only in process memory.
#[derive(Default)]
pub struct MemorySecretStore {
    values: Mutex<HashMap<String, String>>,
}

impl fmt::Debug for MemorySecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<String> = self
            .values
            .lock()
            .map(|values| values.keys().cloned().collect())
            .unwrap_or_default();
        f.debug_struct("MemorySecretStore")
            .field("keys", &names)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// The credential store itself failed; the secret is never included.
    StoreUnavailable(String),
    NotFound(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretError::StoreUnavailable(detail) => {
                write!(f, "the credential store is unavailable: {detail}")
            }
            SecretError::NotFound(name) => write!(f, "no saved secret named {name}"),
        }
    }
}

impl std::error::Error for SecretError {}

/// A named secret store. Implementations must never log values.
pub trait SecretStore: Send + Sync {
    fn set_secret(&self, name: &str, value: &str) -> Result<(), SecretError>;
    fn get_secret(&self, name: &str) -> Result<Option<String>, SecretError>;
    fn delete_secret(&self, name: &str) -> Result<(), SecretError>;
}

impl SecretStore for MemorySecretStore {
    fn set_secret(&self, name: &str, value: &str) -> Result<(), SecretError> {
        self.values
            .lock()
            .map_err(|_| SecretError::StoreUnavailable("locked".to_string()))?
            .insert(name.to_string(), value.to_string());
        Ok(())
    }

    fn get_secret(&self, name: &str) -> Result<Option<String>, SecretError> {
        let values = self
            .values
            .lock()
            .map_err(|_| SecretError::StoreUnavailable("locked".to_string()))?;
        Ok(values.get(name).cloned())
    }

    fn delete_secret(&self, name: &str) -> Result<(), SecretError> {
        self.values
            .lock()
            .map_err(|_| SecretError::StoreUnavailable("locked".to_string()))?
            .remove(name);
        Ok(())
    }
}

/// OS credential-store backed implementation (Windows Credential Manager
/// via the `keyring` crate). The service label is fixed; each secret is
/// one credential under its own account name.
#[derive(Debug, Clone, Copy)]
pub struct KeyringSecretStore {
    service: &'static str,
}

impl Default for KeyringSecretStore {
    fn default() -> Self {
        Self {
            service: "com.molly.studio",
        }
    }
}

impl KeyringSecretStore {
    pub fn new(service: &'static str) -> Self {
        Self { service }
    }

    fn entry(&self, name: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(self.service, name)
            .map_err(|e| SecretError::StoreUnavailable(safe_detail(&e.to_string())))
    }
}

impl SecretStore for KeyringSecretStore {
    fn set_secret(&self, name: &str, value: &str) -> Result<(), SecretError> {
        self.entry(name)?
            .set_password(value)
            .map_err(|e| SecretError::StoreUnavailable(safe_detail(&e.to_string())))
    }

    fn get_secret(&self, name: &str) -> Result<Option<String>, SecretError> {
        match self.entry(name)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::StoreUnavailable(safe_detail(&e.to_string()))),
        }
    }

    fn delete_secret(&self, name: &str) -> Result<(), SecretError> {
        match self.entry(name)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::StoreUnavailable(safe_detail(&e.to_string()))),
        }
    }
}

/// Keeps credential-store error text free of anything resembling a
/// secret: known `keyring` errors never embed the password, but this is
/// the single choke point, so it truncates.
fn safe_detail(detail: &str) -> String {
    let mut text: String = detail.chars().take(160).collect();
    if detail.chars().count() > 160 {
        text.push('…');
    }
    text
}

/// A log-safe stand-in for a secret value: never reveals any of it.
pub fn masked(value: &str) -> String {
    let _ = value;
    "•••".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_store_round_trips_and_deletes() {
        let store = MemorySecretStore::default();
        assert_eq!(store.get_secret("missing").expect("get"), None);
        store
            .set_secret("provider-key", "s3cr3t-value")
            .expect("set");
        assert_eq!(
            store.get_secret("provider-key").expect("get"),
            Some("s3cr3t-value".to_string())
        );
        store.delete_secret("provider-key").expect("delete");
        assert_eq!(store.get_secret("provider-key").expect("get"), None);
    }

    #[test]
    fn debug_output_never_contains_values() {
        let store = MemorySecretStore::default();
        store
            .set_secret("provider-key", "do-not-print-me")
            .expect("set");
        let rendered = format!("{store:?}");
        assert!(!rendered.contains("do-not-print-me"), "leaked: {rendered}");
        assert!(rendered.contains("provider-key"));
    }

    #[test]
    fn masking_reveals_nothing() {
        assert_eq!(masked("do-not-print-me"), "•••");
        assert!(!masked("do-not-print-me").contains("do-not"));
    }

    /// Smoke test against the real Windows Credential Manager. Creates a
    /// uniquely named credential, reads it back, and always deletes it.
    /// Ignored by default because it touches the real store; run with:
    /// `cargo test --manifest-path src-tauri/Cargo.toml secrets:: -- --ignored`
    #[test]
    #[ignore = "hits the real Credential Manager; run with -- --ignored"]
    fn real_credential_manager_round_trip_cleans_up() {
        let store = KeyringSecretStore::new("com.molly.studio.test");
        let name = format!("m1-smoke-{}", uuid::Uuid::new_v4());
        let value = "m1-smoke-value";
        let result = (|| -> Result<(), SecretError> {
            store.set_secret(&name, value)?;
            let got = store.get_secret(&name)?;
            assert_eq!(got.as_deref(), Some(value));
            Ok(())
        })();
        let cleanup = store.delete_secret(&name);
        result.expect("real credential round trip");
        cleanup.expect("real credential cleanup");
        assert_eq!(store.get_secret(&name).expect("get after delete"), None);
    }
}
