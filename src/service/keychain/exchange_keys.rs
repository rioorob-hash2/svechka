//! The read-only API key of each exchange: a key id, its secret, and (OKX) the passphrase that goes
//! with them, saved together as one item of the platform's secret store — the Windows Credential
//! Manager, the macOS Keychain or the Linux Secret Service, whichever `keychain::api_keys` already
//! talks to. One item per exchange (`es.nico.degenview.<venue>/credentials-v1`), so a key is the
//! same kind of thing as Alpaca's or Oanda's beside it.
//!
//! Nothing else holds the secret: not the store's SQLite file, not a log line, not a snapshot. A
//! panel and Settings show [`mask_key`], never the key. The item is read only when a request needs
//! it, and its attributes answer "is a key saved" without a prompt.

#[cfg(test)]
use super::api_keys::KeyBackend;
use super::api_keys::{CredentialPair, CredentialsStore, default_backend};
use super::webhook_secrets::Scope;
use crate::service::market::venue_account::Venue;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// The account name of every exchange's item. It never changes: a new one would be a new item.
const ACCOUNT: &str = "credentials-v1";

/// A key, its secret, and the passphrase OKX asks for beside them.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ExchangeCredentials {
    #[serde(rename = "apiKey")]
    pub api_key: String,
    #[serde(rename = "apiSecret")]
    pub api_secret: String,
    /// OKX: the passphrase chosen when the key was created. Empty for the exchanges that have none.
    #[serde(default, rename = "passphrase")]
    pub passphrase: String,
}

impl CredentialPair for ExchangeCredentials {
    fn fields(&self) -> (&str, &str) {
        (&self.api_key, &self.api_secret)
    }

    fn trimmed(&self) -> Self {
        Self {
            api_key: self.api_key.trim().to_owned(),
            api_secret: self.api_secret.trim().to_owned(),
            passphrase: self.passphrase.trim().to_owned(),
        }
    }
}

pub type ExchangeKeyStore = CredentialsStore<ExchangeCredentials>;

/// The scope of one exchange's item. The Credential Manager and the Secret Service identify an item
/// by its service and account alone, and an app group would be a Keychain-only idea for a key no
/// other app reads.
const fn scope(venue: Venue) -> Scope {
    Scope {
        service: match venue {
            Venue::Bybit => "es.nico.degenview.bybit",
            Venue::Binance => "es.nico.degenview.binance",
            Venue::Okx => "es.nico.degenview.okx",
        },
        shared_group: false,
    }
}

/// The store of `venue`'s key, one per exchange and made once.
pub fn store(venue: Venue) -> &'static ExchangeKeyStore {
    static BYBIT: OnceLock<ExchangeKeyStore> = OnceLock::new();
    static BINANCE: OnceLock<ExchangeKeyStore> = OnceLock::new();
    static OKX: OnceLock<ExchangeKeyStore> = OnceLock::new();
    let store = match venue {
        Venue::Bybit => &BYBIT,
        Venue::Binance => &BINANCE,
        Venue::Okx => &OKX,
    };
    store.get_or_init(|| ExchangeKeyStore::new(default_backend(), scope(venue), ACCOUNT, None))
}

/// A store over `backend`, for the tests and for a caller that brings its own.
#[cfg(test)]
fn with_backend(venue: Venue, backend: Box<dyn KeyBackend>) -> ExchangeKeyStore {
    ExchangeKeyStore::new(backend, scope(venue), ACCOUNT, None)
}

/// Whether a key is saved for this exchange, for anything that only needs to know (the panel's
/// empty state): attributes only, so it never prompts.
pub fn configured(venue: Venue) -> bool {
    store(venue).is_configured()
}

/// The saved key, or `None` when its halves are not there.
pub fn credentials(venue: Venue) -> Option<ExchangeCredentials> {
    let store = store(venue);
    if !store.is_configured() {
        return None;
    }
    let saved = store.credentials();
    saved.is_configured().then_some(saved)
}

/// A key as the interface shows it: its first four characters and its last four, with an ellipsis
/// between. A key too short to tell apart shows its last four only, and a short one is not spelled
/// out at all.
pub fn mask_key(api_key: &str) -> String {
    let key = api_key.trim();
    let characters: Vec<char> = key.chars().collect();
    if characters.is_empty() {
        return String::new();
    }
    if characters.len() <= 8 {
        return format!(
            "\u{2026}{}",
            characters[characters.len().saturating_sub(4)..]
                .iter()
                .collect::<String>()
        );
    }
    let head: String = characters[..4].iter().collect();
    let tail: String = characters[characters.len() - 4..].iter().collect();
    format!("{head}\u{2026}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::keychain::api_keys::{KeyBackend, MemoryBackend};
    use crate::service::webhook::delivery::SecretStoreError;

    fn key(id: &str, secret: &str) -> ExchangeCredentials {
        ExchangeCredentials {
            api_key: id.into(),
            api_secret: secret.into(),
            passphrase: String::new(),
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
        let store = with_backend(Venue::Bybit, Box::new(MemoryBackend::default()));
        assert!(!store.is_configured());
        store.save(&key("  KEY123 ", " s3cret\n")).unwrap();
        assert!(store.is_configured());
        assert_eq!(store.credentials(), key("KEY123", "s3cret"));
        store.save(&key("KEY123", "")).unwrap();
        assert!(!store.is_configured(), "a half key removes the item");
    }

    #[test]
    fn each_exchange_has_its_own_item() {
        assert_eq!(scope(Venue::Bybit).service, "es.nico.degenview.bybit");
        assert_eq!(scope(Venue::Binance).service, "es.nico.degenview.binance");
        assert_eq!(scope(Venue::Okx).service, "es.nico.degenview.okx");
        for venue in Venue::ALL {
            assert!(!scope(venue).shared_group);
        }
        assert_eq!(ACCOUNT, "credentials-v1");
    }

    #[test]
    fn a_passphrase_is_kept_beside_the_key_and_read_by_an_older_item_without_one() {
        // What an earlier build saved for Bybit: two fields, no passphrase.
        let older = r#"{"apiKey":"K","apiSecret":"S"}"#;
        let read: ExchangeCredentials = serde_json::from_str(older).expect("an older item");
        assert_eq!(read, key("K", "S"));
        assert_eq!(read.passphrase, "");

        // OKX's three fields are kept whole, trimmed.
        let store = with_backend(Venue::Okx, Box::new(MemoryBackend::default()));
        store
            .save(&ExchangeCredentials {
                api_key: " K ".into(),
                api_secret: " S ".into(),
                passphrase: " P ".into(),
            })
            .unwrap();
        assert_eq!(
            store.credentials(),
            ExchangeCredentials {
                api_key: "K".into(),
                api_secret: "S".into(),
                passphrase: "P".into(),
            }
        );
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
        assert_eq!(masked, "ZZZZ\u{2026}ZZZZ");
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
            ) -> Result<(), SecretStoreError> {
                self.0.write(scope, account, value)
            }
            fn delete(&self, scope: Scope, account: &str) -> Result<(), SecretStoreError> {
                self.0.delete(scope, account)
            }
        }
        with_backend(Venue::Binance, Box::new(Shared(memory.clone())))
            .save(&key("K1", "S1"))
            .unwrap();
        let second = with_backend(Venue::Binance, Box::new(Shared(memory)));
        assert!(second.is_configured());
        assert_eq!(second.credentials(), key("K1", "S1"));
    }
}
