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
            RestError::Network(message) => {
                let message = message.trim();
                if message.is_empty() {
                    // A request that failed without saying why still owes the person a sentence:
                    // an empty one reaches the sheet as a blank alert.
                    tr!("Svechka Sync could not be reached.").to_owned()
                } else {
                    message.to_owned()
                }
            }
            RestError::Status(status, body) => status_message(status, &body),
            other => other.to_string(),
        };
        Self::Transport { message }
    }
}

/// What a refused request says: PostgREST answers with a JSON body that names its own reason in
/// `message`, plain text is the reason itself, and an answer that names nothing is reported as the
/// status rather than as an empty line the import sheet would show as a blank alert.
fn status_message(status: u16, body: &str) -> String {
    let text = body.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text)
        && let Some(reason) = value.get("message").and_then(|reason| reason.as_str())
        && !reason.trim().is_empty()
    {
        return reason.trim().to_owned();
    }
    if !text.is_empty() && !text.starts_with('{') && !text.starts_with('[') {
        return text.to_owned();
    }
    tr!(
        "Svechka Sync refused the request (HTTP {status}).",
        status = status
    )
    .to_owned()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_its_reason_and_never_reads_as_a_blank_line() {
        // PostgREST says why in its own JSON.
        let refused = RestError::Status(
            404,
            r#"{"code":"PGRST205","details":null,"hint":null,"message":"Could not find the table"}"#
                .to_owned(),
        );
        assert_eq!(
            PortfolioStateError::from(refused).to_string(),
            "Could not find the table"
        );
        // Plain text is the reason itself.
        let plain = RestError::Status(401, "Not signed in".to_owned());
        assert_eq!(
            PortfolioStateError::from(plain).to_string(),
            "Not signed in"
        );
        // An answer that names nothing is the status, not an empty string.
        for refused in [
            RestError::Status(500, String::new()),
            RestError::Status(500, "   ".to_owned()),
            RestError::Status(406, "{}".to_owned()),
            RestError::Network(String::new()),
        ] {
            let message = PortfolioStateError::from(refused).to_string();
            assert!(
                !message.trim().is_empty(),
                "a blank message reached the sheet"
            );
        }
        assert_eq!(
            PortfolioStateError::from(RestError::Status(500, String::new())).to_string(),
            "Svechka Sync refused the request (HTTP 500)."
        );
        assert_eq!(
            PortfolioStateError::from(RestError::Network(String::new())).to_string(),
            "Svechka Sync could not be reached."
        );
    }

    #[test]
    fn the_reasons_that_are_always_words_are_words() {
        for error in [
            PortfolioStateError::Unavailable,
            PortfolioStateError::NotSignedIn,
        ] {
            assert!(!error.to_string().trim().is_empty(), "{error:?}");
        }
    }
}
