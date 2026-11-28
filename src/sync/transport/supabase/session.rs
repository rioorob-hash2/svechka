//! The session Svechka Sync runs under: who is signed in and the tokens that prove it.
//!
//! Only the tokens live here. The password is used once by the sign-in request and is never kept;
//! the app stores the refresh token in the OS keychain, so this type also serves the UI.

use crate::i18n::tr;
use serde::Deserialize;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub user_id: String,
    pub email: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Epoch milliseconds; the access token must be refreshed before this.
    pub expires_at_ms: i64,
}

impl Session {
    pub fn is_fresh(&self, now_ms: i64) -> bool {
        self.expires_at_ms - now_ms > 60_000
    }
}

/// The one session this app has. Shared by the sign-in UI and the transport's thread.
#[derive(Default)]
pub struct SessionStore {
    session: Mutex<Option<Session>>,
}

impl SessionStore {
    pub fn set(&self, session: Session) {
        *self.session.lock().unwrap_or_else(|error| error.into_inner()) = Some(session);
    }

    pub fn clear(&self) {
        *self.session.lock().unwrap_or_else(|error| error.into_inner()) = None;
    }

    pub fn get(&self) -> Option<Session> {
        self.session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn is_signed_in(&self) -> bool {
        self.get().is_some()
    }
}

/// The reply of Supabase Auth, trimmed to what Svechka keeps.
#[derive(Deserialize)]
pub struct AuthReply {
    pub access_token: String,
    pub refresh_token: String,
    #[serde(default)]
    pub expires_in: i64,
    pub user: AuthUser,
}

#[derive(Deserialize)]
pub struct AuthUser {
    pub id: String,
    #[serde(default)]
    pub email: String,
}

impl AuthReply {
    pub fn into_session(self, now_ms: i64) -> Session {
        Session {
            user_id: self.user.id,
            email: self.user.email,
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            expires_at_ms: now_ms + self.expires_in.max(60) * 1000,
        }
    }
}

/// What Supabase says when a sign-in fails, as the user should read it.
pub fn auth_error(status: u16, body: &str) -> String {
    let message = serde_json::from_str::<AuthFailure>(body)
        .ok()
        .and_then(|failure| failure.msg.or(failure.error_description).or(failure.error))
        .unwrap_or_else(|| body.to_owned());
    match status {
        400 | 401 if message.to_lowercase().contains("invalid") => {
            tr!("Wrong email or password").to_owned()
        }
        422 => tr!("That email is not valid").to_owned(),
        429 => tr!("Too many attempts. Try again in a minute.").to_owned(),
        _ => message,
    }
}

#[derive(Deserialize)]
struct AuthFailure {
    msg: Option<String>,
    error_description: Option<String>,
    error: Option<String>,
}
