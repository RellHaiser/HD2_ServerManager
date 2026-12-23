//! SQLite storage for hd2sm (`docs/02-plan.md` §4.2).
//!
//! One database file, opened in WAL mode with foreign keys on. The connection sits behind a mutex and every
//! call runs on tokio's blocking pool, so callers just `await`. Schema changes are numbered migrations
//! (`schema`) applied at open.
//!
//! - [`servers`] — servers, their profiles (passwords sealed with a [`Sealer`]), the active profile, the
//!   resulting [`ServerSpec`](hd2sm_core::config::ServerSpec), and the running process record used to take a
//!   server over after hd2sm restarts.
//! - [`events`] — the per-server event log.
//! - [`bans`] — the ban list with status queries, search and hit counts.
//! - [`settings`] — key/value settings and online backups.
//! - [`users`] — accounts with role assignments, login sessions and one-time tokens (Phase 2).
//! - [`audit`] — the append-only audit log (Phase 2).
//! - [`metrics`] — minute and quarter-hour metric rollups (Phase 2).
//! - [`players`] — player history: visits with name, IP and how they ended; aliases (Phase 3).
//! - [`base`] — base installs and their file manifests (Phase 4).
//! - [`whitelist`] — each server's whitelist entries (Phase 3).
//!
//! Still to come: instances and mods (Phase 4b–4d).

#![forbid(unsafe_code)]

pub mod audit;
pub mod bans;
pub mod base;
pub mod events;
pub mod instances;
pub mod maintenance;
pub mod map_lists;
pub mod metrics;
pub mod mods;
pub mod players;
pub mod public;
pub mod retention;
pub mod rotation;
mod schema;
pub mod servers;
pub mod settings;
pub mod users;
pub mod whitelist;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hd2sm_core::bans::BanError;
use hd2sm_core::secrets::{SealError, Sealer};
use jiff::Timestamp;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

pub use audit::{AuditQuery, AuditRecord, NewAudit};
pub use bans::{BanQuery, BanRecord};
pub use events::{EventQuery, EventRecord, NewEvent};
pub use instances::{InstancePlan, InstanceRecord, NewInstance, UsedMod};
pub use map_lists::ServerMapList;
pub use metrics::MetricRow;
pub use mods::{ModRecord, ModVersionRecord, NewModVersion};
pub use players::{Alias, PlayerQuery, PlayerSession, VisitEnd};
pub use public::{Outcome, PublicActionRecord};
pub use rotation::MapTrouble;
pub use servers::{NewServer, ProfileRecord, ServerRecord};
pub use users::{NewSession, SessionRecord, SessionStage, TokenPurpose, TokenRecord, UserRecord};

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlite(rusqlite::Error),
    /// A unique value is taken (slug, port, profile name) or a port range overlaps.
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(String),
    #[error("stored data is unreadable: {0}")]
    Corrupt(String),
    #[error("cannot open stored secrets: {0}")]
    Seal(#[from] SealError),
    #[error(transparent)]
    Ban(#[from] BanError),
    #[error("database schema version {found} is newer than this hd2sm understands ({known})")]
    TooNew { found: usize, known: usize },
    #[error("the database task stopped unexpectedly")]
    Join,
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(failure, message) = &error
            && failure.code == ErrorCode::ConstraintViolation
        {
            let message = message.clone().unwrap_or_default();
            return if message.contains("FOREIGN KEY") {
                Self::Invalid("it refers to something that does not exist".into())
            } else {
                Self::Conflict(taken(&message).into())
            };
        }
        Self::Sqlite(error)
    }
}

/// What to tell the user when a unique value is taken. SQLite's own message names tables and columns, so it
/// is only used to tell which value it was, never shown.
fn taken(message: &str) -> &'static str {
    const KNOWN: [(&str, &str); 7] = [
        (
            "profiles.name",
            "a profile with this name already exists on this server",
        ),
        ("servers.slug", "a server with this URL name already exists"),
        ("servers.port", "another server already uses this port"),
        (
            "base_installs.name",
            "a base install with this name already exists",
        ),
        (
            "base_installs.path",
            "this folder is already registered as a base install",
        ),
        ("mods.slug", "a mod with this URL name already exists"),
        ("mod_versions.version", "this mod already has that version"),
    ];
    KNOWN
        .iter()
        .find(|(column, _)| message.contains(column))
        .map_or("already taken", |(_, text)| text)
}

/// The database. Cheap to clone; clones share the connection.
#[derive(Clone)]
pub struct Store {
    connection: Arc<Mutex<Connection>>,
    sealer: Arc<dyn Sealer>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("sealer", &self.sealer.scheme())
            .finish_non_exhaustive()
    }
}

/// The newest schema version this build knows, and migrates to.
pub const SCHEMA_VERSION: usize = schema::MIGRATIONS.len();

/// Opens an existing database file as it is: no migrations, never created.
fn open_existing(path: &Path) -> Result<Connection, StoreError> {
    if !path.is_file() {
        return Err(StoreError::NotFound(path.display().to_string()));
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(5))?;
    Ok(connection)
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| StoreError::Join)?
}

/// The schema version of a database file, read without changing it; `None` when there is no file. A file
/// that is not an SQLite database is an error.
pub async fn schema_version_of(path: impl AsRef<Path>) -> Result<Option<usize>, StoreError> {
    let path = path.as_ref().to_owned();
    blocking(move || {
        if !path.exists() {
            return Ok(None);
        }
        let connection = open_existing(&path)?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        Ok(Some(usize::try_from(version).unwrap_or(0)))
    })
    .await
}

/// Writes a consistent copy of a database file to `to` (which must not exist) without migrating it, for
/// the backup taken before a schema update.
pub async fn copy_database(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<(), StoreError> {
    let (from, to) = (from.as_ref().to_owned(), to.as_ref().to_owned());
    blocking(move || {
        if to.exists() {
            return Err(StoreError::Conflict(format!(
                "{} already exists",
                to.display()
            )));
        }
        let connection = open_existing(&from)?;
        connection.execute("VACUUM INTO ?1", [to.to_string_lossy().as_ref()])?;
        Ok(())
    })
    .await
}

/// Creates a database file at an older schema version (tests of upgrades and restores).
#[doc(hidden)]
pub async fn create_at_schema(path: impl AsRef<Path>, version: usize) -> Result<(), StoreError> {
    let path = path.as_ref().to_owned();
    blocking(move || {
        let mut connection = Connection::open(&path)?;
        configure(&connection, true)?;
        schema::migrate_to(&mut connection, version)
    })
    .await
}

impl Store {
    /// Opens (creating if needed) the database file and brings its schema up to date.
    pub async fn open(path: impl AsRef<Path>, sealer: Arc<dyn Sealer>) -> Result<Self, StoreError> {
        let path = path.as_ref().to_owned();
        let connection = tokio::task::spawn_blocking(move || {
            let mut connection = Connection::open(&path)?;
            configure(&connection, true)?;
            schema::migrate(&mut connection)?;
            Ok::<_, StoreError>(connection)
        })
        .await
        .map_err(|_| StoreError::Join)??;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            sealer,
        })
    }

    /// Opens an existing database file to read only (`hd2sm doctor`, which may run as another account
    /// than hd2sm's): never created or migrated, and every write refused. Its schema must be this
    /// build's.
    pub async fn open_to_read(
        path: impl AsRef<Path>,
        sealer: Arc<dyn Sealer>,
    ) -> Result<Self, StoreError> {
        let path = path.as_ref().to_owned();
        let connection = tokio::task::spawn_blocking(move || {
            let connection = open_existing(&path)?;
            connection.pragma_update(None, "query_only", true)?;
            let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if usize::try_from(version).ok() != Some(SCHEMA_VERSION) {
                return Err(StoreError::Invalid(format!(
                    "its schema is version {version}, this hd2sm's is {SCHEMA_VERSION}: start hd2sm \
                     run once to update it"
                )));
            }
            Ok::<_, StoreError>(connection)
        })
        .await
        .map_err(|_| StoreError::Join)??;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            sealer,
        })
    }

    /// A private in-memory database (tests, dry runs).
    pub async fn open_in_memory(sealer: Arc<dyn Sealer>) -> Result<Self, StoreError> {
        let mut connection = Connection::open_in_memory()?;
        configure(&connection, false)?;
        schema::migrate(&mut connection)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            sealer,
        })
    }

    /// Runs `f` with the connection on the blocking pool.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection, &dyn Sealer) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let connection = self.connection.clone();
        let sealer = self.sealer.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = connection.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut connection, sealer.as_ref())
        })
        .await
        .map_err(|_| StoreError::Join)?
    }

    pub async fn schema_version(&self) -> Result<usize, StoreError> {
        self.run(|c, _| {
            let version: i64 = c.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            Ok(usize::try_from(version).unwrap_or(0))
        })
        .await
    }

    /// Writes a consistent copy of the database to `path` (which must not exist) while it stays in use.
    pub async fn backup_to(&self, path: PathBuf) -> Result<(), StoreError> {
        self.run(move |c, _| {
            if path.exists() {
                return Err(StoreError::Conflict(format!(
                    "{} already exists",
                    path.display()
                )));
            }
            c.execute("VACUUM INTO ?1", [path.to_string_lossy().as_ref()])?;
            Ok(())
        })
        .await
    }
}

fn configure(connection: &Connection, file: bool) -> Result<(), StoreError> {
    connection.pragma_update(None, "foreign_keys", true)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    if file {
        let mode: String =
            connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::Invalid(format!(
                "the database could not switch to WAL mode (got {mode})"
            )));
        }
        connection.pragma_update(None, "synchronous", "NORMAL")?;
    }
    Ok(())
}

pub(crate) fn millis(at: Timestamp) -> i64 {
    at.as_millisecond()
}

pub(crate) fn timestamp(millis: i64) -> Result<Timestamp, StoreError> {
    Timestamp::from_millisecond(millis).map_err(|e| StoreError::Corrupt(e.to_string()))
}

pub(crate) fn to_json<T: Serialize>(value: &T) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|e| StoreError::Corrupt(e.to_string()))
}

pub(crate) fn from_json<T: DeserializeOwned>(text: &str) -> Result<T, StoreError> {
    serde_json::from_str(text).map_err(|e| StoreError::Corrupt(e.to_string()))
}

/// A unit enum as its serde name (`"sabre_squadron"`), for text columns.
pub(crate) fn enum_text<T: Serialize>(value: &T) -> Result<String, StoreError> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => Ok(text),
        _ => Err(StoreError::Corrupt("expected a unit enum".into())),
    }
}

pub(crate) fn enum_from<T: DeserializeOwned>(text: String) -> Result<T, StoreError> {
    serde_json::from_value(serde_json::Value::String(text))
        .map_err(|e| StoreError::Corrupt(e.to_string()))
}
