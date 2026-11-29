//! The phone's "Портфель" app keeps its portfolio in the same Supabase project as Svechka Sync,
//! under the same account. This reads it, and nothing else: the row is never written, and turning
//! sync on is not needed — only a signed-in session.
//!
//! Blocking, so the import flow runs it off the frame.

use super::auth;
use super::client::RestError;
use super::log_line;
use crate::i18n::tr;

/// Errors as the user should read them.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PortfolioStateError {
    #[error("{}", tr!("This build has no Svechka Sync, so the cloud portfolio cannot be read."))]
    Unavailable,
    #[error("{}", tr!("Sign in to Svechka Sync to import the cloud portfolio."))]
    NotSignedIn,
    #[error("{message}")]
    Transport { message: String },
}

/// The signed-in account's cloud portfolio, if it has one.
pub struct PortfolioState {
    /// The row's own JSON text, as the phone stored it.
    pub payload: String,
}

impl From<RestError> for PortfolioStateError {
    fn from(error: RestError) -> Self {
        let message = match error {
            RestError::Network(message) | RestError::Status(_, message) => message,
            other => other.to_string(),
        };
        Self::Transport { message }
    }
}

/// Reads the account's cloud portfolio. A stored refresh token signs the user back in, so an app
/// that has synced before needs no password; without one there is nothing to read.
pub fn load() -> Result<Option<PortfolioState>, PortfolioStateError> {
    let Some(auth) = auth::service() else {
        return Err(PortfolioStateError::Unavailable);
    };
    if !auth.is_signed_in() {
        auth.restore();
    }
    if !auth.is_signed_in() {
        return Err(PortfolioStateError::NotSignedIn);
    }
    let Some(row) = auth.client.portfolio_state()? else {
        return Ok(None);
    };
    log_line(&format!(
        "cloud portfolio: {} bytes, revision {}, saved {}",
        row.payload.len(),
        row.revision,
        row.modified_ms
    ));
    Ok(Some(PortfolioState {
        payload: row.payload,
    }))
}
