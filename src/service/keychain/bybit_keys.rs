//! The Bybit API key: one key id and its secret, saved together as one item of the platform's
//! secret store — the Windows Credential Manager (`es.nico.degenview.bybit`, account
//! `credentials-v1`), the macOS Keychain or the Linux Secret Service, whichever
//! `keychain::api_keys` already talks to. Beside Alpaca and Oanda, on the same store type: the
//! attributes answer "is a key saved" without a prompt, and the secret is read only when a request
//! needs it.
//!
//! Nothing else holds the secret: not the store's SQLite file, not a log line, not a snapshot. The
//! panel and Settings show [`mask_key`], never the key.

use crate::service::keychain::api_keys::{
    CredentialPair, CredentialsStore, KeyBackend, default_backend,
};
use crate::service::keychain::webhook_secrets::Scope;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

const BYBIT_SERVICE: &str = "es.nico.degenview.bybit";
const BYBIT_ACCOUNT: &str = "credentials-v1";

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct BybitCredentials {
    #[serde(rename = "apiKey")]
    pub api_key: String,
    #[serde(rename = "apiSecret")]
    pub api_secret: String,
}

impl CredentialPair for BybitCredentials {
    fn fields(&self) -> (&str, &str) {
        (&self.api_key, &self.api_secret)
    }

    fn trimmed(&self) -> Self {
        Self {
            api_key: self.api_key.trim().to_owned(),
            api_secret: self.api_secret.trim().to_owned(),
        }
    }
}

// The Windows Credential Manager and the Linux Secret Service identify an item by its service and
// account alone, and an app group would be a Keychain-only idea for a key no other app reads.
const BYBIT: Scope = Scope {
    service: BYBIT_SERVICE,
    shared_group: false,
};

pub type BybitCredentialsStore = CredentialsStore<BybitCredentials>;

impl BybitCredentialsStore {
    pub fn with_backend(backend: Box<dyn KeyBackend>) -> Self {
        Self::new(backend, BYBIT, BYBIT_ACCOUNT, None)
    }

    pub fn shared() -> &'static Self {
        static STORE: OnceLock<BybitCredentialsStore> = OnceLock::new();
        STORE.get_or_init(|| Self::with_backend(default_backend()))
    }
}

/// Whether a Bybit key is saved, for anything that only needs to know (the tab's empty state):
/// attributes only, so it never prompts.
pub fn configured() -> bool {
    BybitCredentialsStore::shared().is_configured()
}

/// The saved key, or `None` when both halves are not there.
pub fn credentials() -> Option<BybitCredentials> {
    let store = BybitCredentialsStore::shared();
    if !store.is_configured() {
        return None;
    }
    let saved = store.credentials();
    saved.is_configured().then_some(saved)
}

/// A key as the interface shows it: its first four characters and its last four, with an ellipsis
/// between them. A key too short to tell apart shows its last four only, and a short one is not
/// spelled out at all.
pub fn mask_key(api_key: &str) -> String {
    let key = api_key.trim();
    let characters: Vec<char> = key.chars().collect();
    if characters.is_empty() {
        return String::new();
    }
    if characters.len() <= 8 {
        return format!("\u{2026}{}", characters[characters.len().saturating_sub(4)..].iter().collect::<String>());
    }
    let head: String = characters[..4].iter().collect();
    let tail: String = characters[characters.len() - 4..].iter().collect();
    format!("{head}\u{2026}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::keychain::api_keys::MemoryBackend;

    fn store() -> BybitCredentialsStore {
        BybitCredentialsStore::with_backend(Box::new(MemoryBackend::default()))
    }

    fn key(id: &str, secret: &str) -> BybitCredentials {
        BybitCredentials {
            api_key: id.into(),
            api_secret: secret.into(),
        }
    }

    #[test]
    fn a_key_needs_both_halves() {
        assert!(!key("", "").is_configured());
        assert!(!key("abc", "  ").is_configured());
        assert!(key(" abc ", "secret").is_configured());
    }

    #[test]
    fn the_key_saves_trimmed_under_its_own_service_and_reads_back() {
        let store = store();
        assert!(!store.is_configured());
        store.save(&key("  KEY123 ", " s3cret\n")).unwrap();
        assert!(store.is_configured());
        assert_eq!(store.credentials(), key("KEY123", "s3cret"));
        store.save(&key("KEY123", "")).unwrap();
        assert!(!store.is_configured(), "a half key removes the item");
    }

    #[test]
    fn the_service_name_is_the_one_the_documentation_promises() {
        assert_eq!(BYBIT.service, "es.nico.degenview.bybit");
        assert_eq!(BYBIT_ACCOUNT, "credentials-v1");
        assert!(!BYBIT.shared_group);
    }

    #[test]
    fn a_saved_key_is_shown_by_its_ends_only() {
        assert_eq!(mask_key("ABCD1234WXYZ9876"), "ABCD\u{2026}9876");
        assert_eq!(mask_key("  ABCDEFGHIJKL  "), "ABCD\u{2026}IJKL");
        assert_eq!(mask_key("123456789"), "1234\u{2026}6789");
        assert_eq!(mask_key("12345678"), "\u{2026}5678", "eight is too short");
        assert_eq!(mask_key("abcd"), "\u{2026}abcd");
        assert_eq!(mask_key("ab"), "\u{2026}ab");
        assert_eq!(mask_key(""), "");
        // The middle never shows, whatever the key is.
        let long = "Z".repeat(64);
        let masked = mask_key(&long);
        assert_eq!(masked, format!("ZZZZ\u{2026}ZZZZ"));
        assert!(masked.len() < long.len());
    }

    #[test]
    fn a_fresh_store_finds_what_an_earlier_session_saved() {
        let memory = std::sync::Arc::new(MemoryBackend::default());
        struct Shared(std::sync::Arc<MemoryBackend>);
        impl KeyBackend for Shared {
            fn read(&self, scope: Scope, account: &str) -> Option<String> {
                self.0.read(scope, account)
            }
            fn exists(&self, scope: Scope, account: &str) -> bool {
                self.0.exists(scope, account)
            }
            fn write(
                &self,
                scope: Scope,
                account: &str,
                value: &str,
            ) -> Result<(), crate::service::webhook::delivery::SecretStoreError> {
                self.0.write(scope, account, value)
            }
            fn delete(
                &self,
                scope: Scope,
                account: &str,
            ) -> Result<(), crate::service::webhook::delivery::SecretStoreError> {
                self.0.delete(scope, account)
            }
        }
        BybitCredentialsStore::with_backend(Box::new(Shared(memory.clone())))
            .save(&key("K1", "S1"))
            .unwrap();
        let second = BybitCredentialsStore::with_backend(Box::new(Shared(memory)));
        assert!(second.is_configured());
        assert_eq!(second.credentials(), key("K1", "S1"));
    }
}
