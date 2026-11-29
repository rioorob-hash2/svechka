//! Svechka Sync: the same sync engine that iCloud drives, over the project's Supabase database.
//!
//! The engine above this module only knows [`SyncTransport`](super::SyncTransport): commands in,
//! events out. This implementation turns them into PostgREST calls against
//! `public.svechka_records`, one row per entity, guarded by the row's `revision` column, which is
//! this cloud's equivalent of CloudKit's change tag.

/// The shared Supabase project Svechka Sync lives in. The anon key is public by design:
/// row level security is what keeps one account's rows away from another's.
pub const SUPABASE_URL: &str = "https://rnurpckejuppegwanzzi.supabase.co";
pub const SUPABASE_ANON_KEY: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6InJudXJwY2tlanVwcGVnd2FuenppIiwicm9sZSI6ImFub24iLCJpYXQiOjE3OTU3OTAyNzEsImV4cCI6MjExMTM2NjI3MX0.xtURObF6_IY3OVOTz9pCf7KsXXKeraFX9MoqOZpcSOQ";

pub mod auth;
pub mod client;
/// The phone's "Портфель" app keeps its portfolio in this project too; read-only.
pub mod portfolio;
pub mod session;

use super::{
    AccountStatus, ErrorKind, EventSink, SendFailure, SentDeleted, SentSaved, StagedChange,
    StagedOp, SyncTransport, TransportCommand, TransportEvent, TransportFactory,
};
use crate::i18n::tr;
use client::{RestClient, RestError};
use session::SessionStore;
use std::sync::Arc;

/// The checkpoint the engine keeps for this cloud: the newest `modified_ms` it has seen, as text.
fn checkpoint_bytes(since_ms: i64) -> Vec<u8> {
    since_ms.to_string().into_bytes()
}

fn checkpoint_from(bytes: Option<&[u8]>) -> i64 {
    bytes
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// Builds the connection. One factory lives for the app's lifetime; a transport is created when
/// sync is switched on and dropped when it is switched off.
pub struct SupabaseFactory {
    base_url: String,
    publishable_key: String,
    sessions: Arc<SessionStore>,
}

impl SupabaseFactory {
    pub fn new(base_url: impl Into<String>, publishable_key: impl Into<String>) -> Self {
        let base_url = base_url.into();
        let publishable_key = publishable_key.into();
        let sessions = Arc::new(SessionStore::default());
        auth::install(&base_url, &publishable_key, sessions.clone());
        Self {
            base_url,
            publishable_key,
            sessions,
        }
    }

    /// The session store the sign-in UI writes to and the transport reads from.
    pub fn sessions(&self) -> Arc<SessionStore> {
        self.sessions.clone()
    }

    fn client(&self) -> RestClient {
        RestClient::new(&self.base_url, &self.publishable_key, self.sessions.clone())
    }
}

impl TransportFactory for SupabaseFactory {
    fn environment(&self) -> Result<String, String> {
        if self.base_url.is_empty() || self.publishable_key.is_empty() {
            return Err(tr!("Svechka Sync is not configured").to_owned());
        }
        Ok("Supabase".to_owned())
    }

    fn create(&self, events: EventSink) -> Box<dyn SyncTransport + Send> {
        Box::new(SupabaseTransport {
            client: self.client(),
            events,
            zone: String::new(),
            since_ms: 0,
            staged: Vec::new(),
        })
    }
}

/// One connection to the cloud, driven by the sync worker's thread.
struct SupabaseTransport {
    client: RestClient,
    events: EventSink,
    #[allow(dead_code)] // Kept for the log line and the day the cloud names zones differently.
    zone: String,
    since_ms: i64,
    staged: Vec<(StagedChange, Option<Vec<u8>>)>,
}

impl SupabaseTransport {
    fn emit(&self, event: TransportEvent) {
        (self.events)(event);
    }

    fn error(&self, kind: ErrorKind, message: impl Into<String>) {
        let message = message.into();
        log_line(&format!("error {kind:?}: {message}"));
        self.emit(TransportEvent::Error { kind, message });
    }

    fn on_start(&mut self, zone: String, engine_state: Option<Vec<u8>>) {
        self.zone = zone;
        self.since_ms = checkpoint_from(engine_state.as_deref());
        self.emit(TransportEvent::Ready);
    }

    fn on_account_check(&self) {
        // A stored refresh token signs the user back in without a password.
        if self.client.session().is_none()
            && let Some(service) = auth::service()
        {
            service.restore();
        }
        match self.client.session() {
            Some(session) => self.emit(TransportEvent::Account(AccountStatus::Available {
                user_hash: session.user_id,
            })),
            None => self.emit(TransportEvent::Account(AccountStatus::NoAccount)),
        }
    }

    fn on_send(&mut self) {
        let staged = std::mem::take(&mut self.staged);
        let mut saved = Vec::new();
        let mut deleted = Vec::new();
        let mut failed = Vec::new();
        for (change, system_fields) in staged {
            let name = change.name.render();
            let result = match &change.op {
                StagedOp::Save { record, .. } => self.client.save(record, system_fields.as_deref()),
                StagedOp::Delete => self.client.delete(&name),
            };
            match result {
                Ok(()) => match change.op {
                    StagedOp::Save { record, .. } => saved.push(SentSaved {
                        outbox_seq: change.outbox_seq,
                        name: record.name.render(),
                        // The revision we wrote is the tag the next conditional save checks.
                        system_fields: record.revision.to_string().into_bytes(),
                    }),
                    StagedOp::Delete => deleted.push(SentDeleted {
                        outbox_seq: change.outbox_seq,
                        name,
                    }),
                },
                Err(RestError::Conflict(server)) => failed.push(SendFailure {
                    outbox_seq: change.outbox_seq,
                    name,
                    kind: ErrorKind::ServerRecordChanged,
                    retry_after_s: None,
                    message: tr!("The record changed in another copy").to_owned(),
                    server_record: server,
                }),
                Err(RestError::Missing) => failed.push(SendFailure {
                    outbox_seq: change.outbox_seq,
                    name,
                    kind: ErrorKind::UnknownItem,
                    retry_after_s: None,
                    message: tr!("The record no longer exists").to_owned(),
                    server_record: None,
                }),
                Err(RestError::Network(message)) => failed.push(SendFailure {
                    outbox_seq: change.outbox_seq,
                    name,
                    kind: ErrorKind::Network,
                    retry_after_s: None,
                    message,
                    server_record: None,
                }),
                Err(RestError::Status(code, message)) => failed.push(SendFailure {
                    outbox_seq: change.outbox_seq,
                    name,
                    kind: kind_for(code),
                    retry_after_s: None,
                    message,
                    server_record: None,
                }),
            }
        }
        log_line(&format!(
            "send: saved={} deleted={} failed={}{}",
            saved.len(),
            deleted.len(),
            failed.len(),
            failed
                .first()
                .map(|failure| format!(
                    " first: {} {} {:?}",
                    failure.name, failure.message, failure.kind
                ))
                .unwrap_or_default()
        ));
        self.emit(TransportEvent::Sent {
            saved,
            deleted,
            failed,
        });
    }

    fn on_fetch(&mut self) {
        let rows = match self.client.fetch_since(self.since_ms) {
            Ok(rows) => rows,
            Err(RestError::Network(message)) => {
                self.emit(TransportEvent::Network { available: false });
                self.error(ErrorKind::Network, message);
                return;
            }
            Err(error) => {
                self.error(kind_of(&error), error.to_string());
                return;
            }
        };
        let mut records = Vec::new();
        let mut deletions = Vec::new();
        let mut newest = self.since_ms;
        for row in rows {
            newest = newest.max(row.modified_ms);
            if row.deleted {
                deletions.push(row.record_name);
                continue;
            }
            records.push(client::raw_from_row(row));
        }
        self.since_ms = newest;
        self.emit(TransportEvent::Network { available: true });
        self.emit(TransportEvent::Fetched { records, deletions });
        self.emit(TransportEvent::State(checkpoint_bytes(newest)));
        self.emit(TransportEvent::FetchComplete);
    }

    fn on_delete_zone(&self) {
        match self.client.delete_all() {
            Ok(()) => self.emit(TransportEvent::ZoneDeleted),
            Err(error) => self.error(kind_of(&error), error.to_string()),
        }
    }
}

impl SyncTransport for SupabaseTransport {
    fn send(&mut self, command: TransportCommand) {
        match command {
            TransportCommand::Start { zone, engine_state } => {
                self.on_start(zone, engine_state);
            }
            TransportCommand::AccountCheck => self.on_account_check(),
            // The table is created once by the migration; there is no zone to make per device.
            TransportCommand::EnsureZone => self.emit(TransportEvent::Ready),
            TransportCommand::Stage { changes, .. } => {
                for change in changes {
                    self.staged.push((change, None));
                }
            }
            TransportCommand::Send => self.on_send(),
            TransportCommand::Fetch => self.on_fetch(),
            TransportCommand::DeleteZone => self.on_delete_zone(),
            TransportCommand::Stop => {}
        }
    }
}

/// Appends one line to `sync.log` in the app's data folder. Sync failures otherwise leave no trace
/// a user can send us, and the network is exactly where they happen.
pub(crate) fn log_line(text: &str) {
    use std::io::Write;
    let Some(dir) = crate::paths::data_dir() else {
        return;
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("sync.log"))
    {
        let _ = writeln!(file, "[{stamp}] {text}");
    }
}

fn kind_for(status: u16) -> ErrorKind {
    match status {
        401 | 403 => ErrorKind::Permission,
        404 => ErrorKind::UnknownItem,
        413 => ErrorKind::TooLarge,
        429 => ErrorKind::RateLimited,
        _ => ErrorKind::Unknown,
    }
}

fn kind_of(error: &RestError) -> ErrorKind {
    match error {
        RestError::Network(_) => ErrorKind::Network,
        RestError::Status(code, _) => kind_for(*code),
        RestError::Missing => ErrorKind::UnknownItem,
        RestError::Conflict(_) => ErrorKind::ServerRecordChanged,
    }
}
