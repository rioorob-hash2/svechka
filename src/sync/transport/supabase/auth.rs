//! The sign-in surface of Svechka Sync: who is signed in, and the two calls that change it.
//!
//! The transport reads the same [`SessionStore`], so a sign-in here is what turns syncing on. The
//! password never leaves the request that proves it; only the refresh token is kept.

use super::client::RestClient;
use super::log_line;
use super::session::SessionStore;
use std::sync::{Arc, OnceLock};

/// One service per process: created by the app's factory, used by the Settings page and by the
/// sync worker's thread.
pub struct AuthService {
    pub(super) client: RestClient,
    pub(super) sessions: Arc<SessionStore>,
}

impl AuthService {
    pub fn is_signed_in(&self) -> bool {
        self.sessions.is_signed_in()
    }

    pub fn email(&self) -> Option<String> {
        self.sessions.get().map(|session| session.email)
    }

    /// Blocking network call; the UI runs it off the frame.
    pub fn sign_in(&self, email: &str, password: &str) -> Result<String, String> {
        let session = self.client.sign_in(email.trim(), password)?;
        remember(&session);
        Ok(session.email)
    }

    /// Signs in again from the stored refresh token, for the start of a session. Blocking, so the
    /// transport's own thread calls it; a stored token that the cloud refuses is dropped.
    pub fn restore(&self) -> bool {
        if self.sessions.is_signed_in() {
            return true;
        }
        let Some(saved) = crate::service::keychain::sync_session::SyncSessionStore::shared().load()
        else {
            return false;
        };
        self.sessions.set(super::session::Session {
            user_id: saved.user_id,
            email: saved.email,
            access_token: String::new(),
            refresh_token: saved.refresh_token,
            expires_at_ms: 0,
        });
        match self.client.refresh() {
            Ok(session) => {
                remember(&session);
                true
            }
            Err(message) => {
                log_line(&format!("restore failed: {message}"));
                self.sessions.clear();
                crate::service::keychain::sync_session::SyncSessionStore::shared().clear();
                false
            }
        }
    }

    pub fn sign_out(&self) {
        self.sessions.clear();
        crate::service::keychain::sync_session::SyncSessionStore::shared().clear();
    }
}

static SERVICE: OnceLock<Arc<AuthService>> = OnceLock::new();

/// Registers the process's sign-in service (the first factory created wins) and hands it back.
pub(super) fn install(base_url: &str, key: &str, sessions: Arc<SessionStore>) -> Arc<AuthService> {
    SERVICE
        .get_or_init(|| {
            Arc::new(AuthService {
                client: RestClient::new(base_url, key, sessions.clone()),
                sessions,
            })
        })
        .clone()
}

/// The service, once the app has built its factory.
pub fn service() -> Option<Arc<AuthService>> {
    SERVICE.get().cloned()
}

/// Writes the refresh token to the OS secret store so the next start needs no password.
fn remember(session: &super::session::Session) {
    crate::service::keychain::sync_session::SyncSessionStore::shared().save(
        &crate::service::keychain::sync_session::SavedSession {
            email: session.email.clone(),
            user_id: session.user_id.clone(),
            refresh_token: session.refresh_token.clone(),
        },
    );
}