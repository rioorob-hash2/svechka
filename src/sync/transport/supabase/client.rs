//! PostgREST and Auth calls for Svechka Sync. Nothing here knows about the sync engine: it moves
//! rows and tokens, and reports failures in the four shapes the transport acts on.

use super::session::{AuthReply, Session, SessionStore, auth_error};
use crate::i18n::tr;
use crate::sync::record::{RecordName, SyncRecord, to_wire};
use crate::sync::transport::RawRecord;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TABLE: &str = "svechka_records";
/// The phone's "Портфель" app keeps its portfolio here, in this same project and under the same
/// account. Svechka only reads it.
const PORTFOLIO_TABLE: &str = "portfolio_state";
const PAGE: usize = 200;
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum RestError {
    /// The network refused or failed; the engine retries.
    Network(String),
    /// A reply the transport does not act on specially.
    Status(u16, String),
    /// The row this save was based on is gone.
    Missing,
    /// Someone else wrote the row since this copy last saw it.
    Conflict(Option<RawRecord>),
}

impl std::fmt::Display for RestError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(message) => write!(out, "{message}"),
            Self::Status(_, message) => write!(out, "{message}"),
            Self::Missing => write!(out, "{}", tr!("The record no longer exists")),
            Self::Conflict(_) => write!(out, "{}", tr!("The record changed in another copy")),
        }
    }
}

/// One row of `public.svechka_records` as the transport sees it.
#[derive(Debug, Clone, Deserialize)]
pub struct Row {
    pub record_name: String,
    pub schema_version: u32,
    pub revision: u64,
    pub origin_device: String,
    pub modified_ms: i64,
    pub payload: String,
    #[serde(default)]
    pub deleted: bool,
}

impl Row {
    pub fn payload_bytes(&self) -> Vec<u8> {
        BASE64.decode(self.payload.as_bytes()).unwrap_or_default()
    }
}

/// One row of `public.portfolio_state`: the "Портфель" app's portfolio, its own JSON as text.
#[derive(Debug, Clone, Deserialize)]
pub struct PortfolioStateRow {
    pub payload: String,
    pub revision: u64,
    pub modified_ms: i64,
}

/// What the transport turns a row into: the same envelope CloudKit delivered.
pub fn raw_from_row(row: Row) -> RawRecord {
    let name = row.record_name.clone();
    let payload = {
        let decoded = row.payload_bytes();
        crate::sync::record::from_wire(decoded).unwrap_or_default()
    };
    RawRecord {
        name,
        schema_version: row.schema_version,
        revision: row.revision,
        origin_device: row.origin_device,
        modified_ms: row.modified_ms,
        payload,
        system_fields: row.revision.to_string().into_bytes(),
    }
}

pub struct RestClient {
    base_url: String,
    key: String,
    sessions: Arc<SessionStore>,
    agent: ureq::Agent,
}

impl RestClient {
    pub fn new(base_url: &str, key: &str, sessions: Arc<SessionStore>) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            key: key.to_owned(),
            sessions,
            agent: ureq::Agent::new_with_config(
                ureq::Agent::config_builder()
                    .timeout_global(Some(TIMEOUT))
                    .http_status_as_error(false)
                    .build(),
            ),
        }
    }

    pub fn session(&self) -> Option<Session> {
        self.sessions.get()
    }

    fn rest_url(&self, query: &str) -> String {
        self.table_url(TABLE, query)
    }

    fn table_url(&self, table: &str, query: &str) -> String {
        format!("{}/rest/v1/{table}?{query}", self.base_url)
    }

    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_millis() as i64)
            .unwrap_or(0)
    }

    // MARK: Session

    /// Signs in with a password. The password is not stored anywhere.
    #[allow(dead_code)] // Used by the Settings ? Sync sign-in, wired next.
    pub fn sign_in(&self, email: &str, password: &str) -> Result<Session, String> {
        let body = serde_json::json!({ "email": email, "password": password });
        let (status, text) = self
            .auth_call("token?grant_type=password", &body.to_string())
            .map_err(|error| error.to_string())?;
        if status >= 400 {
            return Err(auth_error(status, &text));
        }
        let reply: AuthReply = serde_json::from_str(&text)
            .map_err(|_| tr!("Unexpected reply from Supabase").to_owned())?;
        let session = reply.into_session(Self::now_ms());
        self.sessions.set(session.clone());
        Ok(session)
    }

    /// Exchanges the refresh token for a fresh access token.
    pub fn refresh(&self) -> Result<Session, String> {
        let current = self
            .session()
            .ok_or_else(|| tr!("Not signed in").to_owned())?;
        let body = serde_json::json!({ "refresh_token": current.refresh_token });
        let (status, text) = self
            .auth_call("token?grant_type=refresh_token", &body.to_string())
            .map_err(|error| error.to_string())?;
        if status >= 400 {
            self.sessions.clear();
            return Err(auth_error(status, &text));
        }
        let reply: AuthReply = serde_json::from_str(&text)
            .map_err(|_| tr!("Unexpected reply from Supabase").to_owned())?;
        let session = reply.into_session(Self::now_ms());
        self.sessions.set(session.clone());
        Ok(session)
    }

    fn auth_call(&self, path: &str, body: &str) -> Result<(u16, String), ureq::Error> {
        let url = format!("{}/auth/v1/{path}", self.base_url);
        let response = self
            .agent
            .post(&url)
            .header("apikey", &self.key)
            .header("content-type", "application/json")
            .send(body)?;
        let status = response.status().as_u16();
        let text = response.into_body().read_to_string().unwrap_or_default();
        Ok((status, text))
    }

    // MARK: Rows

    /// Writes one record: a guarded update when the row exists, an insert when it does not.
    pub fn save(
        &self,
        record: &SyncRecord,
        _system_fields: Option<&[u8]>,
    ) -> Result<(), RestError> {
        let session = self
            .session()
            .ok_or(RestError::Status(401, tr!("Not signed in").to_owned()))?;
        let name = record.name.render();
        let wire = to_wire(&record.payload).ok_or_else(|| {
            RestError::Status(413, tr!("This item is too large to sync").to_owned())
        })?;
        let body = serde_json::json!({
            "user_id": session.user_id,
            "record_name": name,
            "entity_type": record.name.kind.prefix(),
            "schema_version": record.schema_version,
            "revision": record.revision,
            "origin_device": record.origin_device,
            "modified_ms": record.modified_ms,
            "payload": BASE64.encode(&wire),
            "deleted": false,
        });

        let query = format!(
            "user_id=eq.{}&record_name=eq.{}&revision=eq.{}",
            session.user_id,
            encode(&name),
            record.revision.saturating_sub(1).max(0)
        );
        // `return=representation` is what tells us whether the guarded update matched: an update
        // that matched nothing answers 204 with an empty array, and that is a row to insert.
        let (status, text) = self.request_prefer(
            "PATCH",
            &self.rest_url(&query),
            &body.to_string(),
            true,
            "return=representation",
        )?;
        if status >= 300 {
            return Err(RestError::Status(status, text));
        }
        let matched: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap_or_default();
        if !matched.is_empty() {
            return Ok(());
        }

        // No row yet (or the guarded update matched none): insert, which fails loudly on a race.
        let (status, text) = self.request("POST", &self.rest_url(""), &body.to_string(), true)?;
        match status {
            200 | 201 | 204 => Ok(()),
            409 => Err(RestError::Conflict(self.server_record(&name).ok())),
            403 | 401 => Err(RestError::Status(status, text)),
            _ => Err(RestError::Status(status, text)),
        }
    }

    /// Removes one row. A row that was already gone counts as removed — the wanted state is the
    /// same — but the call says so in the log instead of claiming it deleted something.
    pub fn delete(&self, name: &str) -> Result<(), RestError> {
        let session = self
            .session()
            .ok_or(RestError::Status(401, tr!("Not signed in").to_owned()))?;
        let query = format!(
            "user_id=eq.{}&record_name=eq.{}",
            session.user_id,
            encode(name)
        );
        let (status, text) = self.request_prefer(
            "DELETE",
            &self.rest_url(&query),
            "",
            true,
            "return=representation",
        )?;
        if status >= 300 {
            return Err(RestError::Status(status, text));
        }
        let removed: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap_or_default();
        if removed.is_empty() {
            super::log_line(&format!("delete {name}: already absent"));
        }
        Ok(())
    }

    pub fn delete_all(&self) -> Result<(), RestError> {
        let session = self
            .session()
            .ok_or(RestError::Status(401, tr!("Not signed in").to_owned()))?;
        let query = format!("user_id=eq.{}", session.user_id);
        let (status, text) = self.request("DELETE", &self.rest_url(&query), "", true)?;
        if status < 300 {
            Ok(())
        } else {
            Err(RestError::Status(status, text))
        }
    }

    /// Every row of this account newer than `since_ms`, oldest first.
    pub fn fetch_since(&self, since_ms: i64) -> Result<Vec<Row>, RestError> {
        let session = self
            .session()
            .ok_or(RestError::Status(401, tr!("Not signed in").to_owned()))?;
        let mut rows = Vec::new();
        let mut offset = 0;
        loop {
            let query = format!(
                "select=record_name,schema_version,revision,origin_device,modified_ms,payload,deleted\
                 &user_id=eq.{}&modified_ms=gt.{}&order=modified_ms.asc,record_name.asc&limit={PAGE}&offset={offset}",
                session.user_id, since_ms
            );
            let (status, text) = self.request("GET", &self.rest_url(&query), "", true)?;
            if status >= 300 {
                return Err(RestError::Status(status, text));
            }
            let page: Vec<Row> = serde_json::from_str(&text).map_err(|_| {
                RestError::Network(tr!("Unexpected reply from Supabase").to_owned())
            })?;
            let got = page.len();
            rows.extend(page);
            if got < PAGE {
                return Ok(rows);
            }
            offset += got;
        }
    }

    // MARK: The phone's portfolio

    /// The "Портфель" app's saved portfolio for this account, when it has one. Read-only: the app
    /// never writes this row, and the sync engine never sees it.
    pub fn portfolio_state(&self) -> Result<Option<PortfolioStateRow>, RestError> {
        let session = self
            .session()
            .ok_or(RestError::Status(401, tr!("Not signed in").to_owned()))?;
        let query = format!(
            "select=payload,revision,modified_ms&user_id=eq.{}&portfolio_id=eq.main&limit=1",
            session.user_id
        );
        let url = self.table_url(PORTFOLIO_TABLE, &query);
        let (status, text) = self.request("GET", &url, "", true)?;
        if status >= 300 {
            return Err(RestError::Status(status, text));
        }
        let rows: Vec<PortfolioStateRow> = serde_json::from_str(&text)
            .map_err(|_| RestError::Network(tr!("Unexpected reply from Supabase").to_owned()))?;
        Ok(rows.into_iter().next())
    }

    fn server_record(&self, name: &str) -> Result<RawRecord, RestError> {
        let session = self
            .session()
            .ok_or(RestError::Status(401, tr!("Not signed in").to_owned()))?;
        let query = format!(
            "select=record_name,schema_version,revision,origin_device,modified_ms,payload,deleted\
             &user_id=eq.{}&record_name=eq.{}",
            session.user_id,
            encode(name)
        );
        let (status, text) = self.request("GET", &self.rest_url(&query), "", true)?;
        if status >= 300 {
            return Err(RestError::Status(status, text));
        }
        let rows: Vec<Row> = serde_json::from_str(&text)
            .map_err(|_| RestError::Network(tr!("Unexpected reply from Supabase").to_owned()))?;
        rows.into_iter()
            .next()
            .map(raw_from_row)
            .ok_or(RestError::Missing)
    }

    /// One REST call, refreshing an expired session once before reporting a failure.
    fn request(
        &self,
        method: &str,
        url: &str,
        body: &str,
        retry_after_refresh: bool,
    ) -> Result<(u16, String), RestError> {
        self.request_prefer(method, url, body, retry_after_refresh, "return=minimal")
    }

    /// The same call with the `Prefer` header the caller needs (a save asks for the written row).
    fn request_prefer(
        &self,
        method: &str,
        url: &str,
        body: &str,
        retry_after_refresh: bool,
        prefer: &str,
    ) -> Result<(u16, String), RestError> {
        let session = self
            .session()
            .ok_or(RestError::Status(401, tr!("Not signed in").to_owned()))?;
        let send = |token: &str| -> Result<(u16, String), RestError> {
            let bearer = format!("Bearer {token}");
            let response = match method {
                "GET" => self
                    .agent
                    .get(url)
                    .header("apikey", &self.key)
                    .header("authorization", &bearer)
                    .header("prefer", prefer)
                    .call(),
                "DELETE" => self
                    .agent
                    .delete(url)
                    .header("apikey", &self.key)
                    .header("authorization", &bearer)
                    .header("prefer", prefer)
                    .call(),
                "POST" => self
                    .agent
                    .post(url)
                    .header("apikey", &self.key)
                    .header("authorization", &bearer)
                    .header("content-type", "application/json")
                    .header("prefer", prefer)
                    .send(body),
                "PATCH" => self
                    .agent
                    .patch(url)
                    .header("apikey", &self.key)
                    .header("authorization", &bearer)
                    .header("content-type", "application/json")
                    .header("prefer", prefer)
                    .send(body),
                other => return Err(RestError::Network(format!("unsupported method {other}"))),
            };
            match response {
                Ok(response) => {
                    let status = response.status().as_u16();
                    let text = response.into_body().read_to_string().unwrap_or_default();
                    Ok((status, text))
                }
                Err(error) => Err(RestError::Network(error.to_string())),
            }
        };

        let (status, text) = send(&session.access_token)?;
        if matches!(status, 401) && retry_after_refresh {
            let refreshed = self
                .refresh()
                .map_err(|message| RestError::Status(401, message))?;
            return send(&refreshed.access_token);
        }
        Ok((status, text))
    }
}

/// Percent-encodes the characters a PostgREST filter value cannot carry raw.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' | b'~' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The record name a row belongs to, for callers that only have the row.
#[allow(dead_code)] // Callers arrive with the Settings ? Sync UI.
pub fn row_name(row: &Row) -> Option<RecordName> {
    RecordName::parse(&row.record_name)
}
