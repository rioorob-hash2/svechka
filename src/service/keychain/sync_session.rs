//! The Svechka Sync session kept between starts: who is signed in and the refresh token that
//! proves it, in the operating system's secret store (Credential Manager on Windows). The password
//! is never written anywhere; the access token is not stored either, because it expires anyway.

use crate::service::keychain::api_keys::{KeyBackend, default_backend};
use crate::service::keychain::webhook_secrets::Scope;
use std::sync::OnceLock;

const SERVICE: &str = "ru.svechka.app.sync";
const SCOPE: Scope = Scope {
    service: SERVICE,
    shared_group: false,
};
const ACCOUNT: &str = "session-v1";

/// What survives a restart, as one line of JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSession {
    pub email: String,
    pub user_id: String,
    pub refresh_token: String,
}

impl SavedSession {
    fn encode(&self) -> String {
        serde_json::json!({
            "email": self.email,
            "user_id": self.user_id,
            "refresh_token": self.refresh_token,
        })
        .to_string()
    }

    fn decode(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        Some(Self {
            email: value.get("email")?.as_str()?.to_owned(),
            user_id: value.get("user_id")?.as_str()?.to_owned(),
            refresh_token: value.get("refresh_token")?.as_str()?.to_owned(),
        })
    }
}

pub struct SyncSessionStore {
    backend: Box<dyn KeyBackend>,
}

impl SyncSessionStore {
    pub fn with_backend(backend: Box<dyn KeyBackend>) -> Self {
        Self { backend }
    }

    pub fn shared() -> &'static Self {
        static STORE: OnceLock<SyncSessionStore> = OnceLock::new();
        STORE.get_or_init(|| Self::with_backend(default_backend()))
    }

    pub fn load(&self) -> Option<SavedSession> {
        let text = self.backend.read(SCOPE, ACCOUNT)?;
        SavedSession::decode(&text)
    }

    pub fn save(&self, session: &SavedSession) {
        let _ = self.backend.write(SCOPE, ACCOUNT, &session.encode());
    }

    pub fn clear(&self) {
        let _ = self.backend.delete(SCOPE, ACCOUNT);
    }
}
