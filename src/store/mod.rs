//! The store for gateway keys, provider accounts and the usage ledger. The
//! rules are here and beside it; the SQL is in the backend.

mod accounts;
mod attempts;
mod days;
mod keys;
mod ledger;
mod listing;
mod master;
mod outage;
mod parallel;
mod postgres;
mod projects;
mod queue;
mod refreshes;
mod refusals;
mod reports;
mod requests;
mod reset;
mod rotate;
mod sessions;
mod sqlite;
mod uncounted;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

pub use accounts::{Account, AccountKind};
pub(crate) use attempts::{AttemptRow, AttemptSum};
pub(crate) use keys::KeySnapshot;
pub use keys::{FoundKey, FoundProject, GatewayKey, KeyChange, KeyTimes};
pub use ledger::{
    GroupBy, KeyUse, LedgerRow, ReportOf, ReportRow, Scope, Step, StepRow, Totals, cost,
};
pub use listing::{ListedKey, ListedProject};
pub(crate) use outage::{UNAVAILABLE_MESSAGE, log_unavailable, log_unbound, log_unrecorded};
pub use postgres::{PgTarget, TargetError};
pub(crate) use projects::ProjectSnapshot;
pub use projects::{DEFAULT_PROJECT, Project, Providers};
pub(crate) use refusals::RefusalRow;
pub use requests::{RequestFilter, RequestOf, RequestRow, new_request_id};
pub use reset::{Cleared, Reset};
pub(crate) use sessions::{LIFETIME, REFRESH, SharedSessions};
pub(crate) use sqlite::{check_value, copy_database, is_sound};
pub use uncounted::Uncounted;
#[cfg(test)]
pub(crate) use {
    postgres::{CALL_TIME, REPORT_TIME},
    reports::{FLUSH_WAIT, TURN_WAIT},
};

/// Why the database cannot be reached: words of our own, which name no host,
/// user or database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Cause {
    #[error("connection refused")]
    ConnectionRefused,
    #[error("name lookup failed")]
    NameLookup,
    #[error("TLS failed")]
    Tls,
    #[error("timed out")]
    TimedOut,
    #[error("sign-in refused")]
    SignInRefused,
    #[error("the server does not accept writes")]
    NoWrites,
    #[error("the server is shutting down or starting")]
    ShuttingDown,
    #[error("no connection free")]
    NoConnection,
    #[error("other")]
    Other,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("cannot create the database file: {0}")]
    Create(std::io::Error),
    #[error("database error: {0}")]
    Sqlite(rusqlite::Error),
    /// Not a source: its words are shown only as `shown` allows.
    #[error("database error: {}", postgres::shown(.0))]
    Postgres(Arc<sqlx::Error>),
    #[error("the database cannot be reached: {0}")]
    Unavailable(Cause),
    #[error("other reports are still running; try again later")]
    ReportsBusy,
    #[error("the database lock is poisoned by an earlier panic")]
    Poisoned,
    #[error("the database call was cancelled")]
    Cancelled,
    /// The same call would fail the same way again.
    #[error("the database call failed unexpectedly")]
    Panicked,
    #[error("database schema version {0} is not supported by this build")]
    NewerSchema(i64),
    #[error("bringing the database schema up to date took too long")]
    SchemaTimedOut,
    #[error(
        "the report did not finish in the time it is given; for `torii usage`, a shorter --since \
         may help"
    )]
    ReportTimedOut,
    #[error("a key with that label already exists")]
    DuplicateLabel,
    #[error("The key changed in the meantime. Reload the page and try again.")]
    KeyChanged,
    #[error("that provider already has an account with that name")]
    DuplicateAccount,
    #[error("no such account")]
    NoSuchAccount,
    /// A secret of another kind was to replace a `chatgpt` account's.
    #[error("that account is a ChatGPT sign-in")]
    ChatGptAccount,
    #[error("no such key")]
    NoSuchKey,
    #[error("provider `{0}` is not allowed in that project")]
    ProviderNotInProject(String),
    #[error("a project with that name already exists")]
    DuplicateProject,
    #[error("no such project")]
    NoSuchProject,
    #[error("the project still has keys; move or delete them first")]
    ProjectInUse,
    #[error("the default project cannot be renamed or deleted")]
    DefaultProject,
    #[error(
        "the master key opens none of the stored accounts, so none can be added: restore the key \
         they were added with and restart torii"
    )]
    MasterKeyUnknown,
    #[error(
        "the master key of this database was changed while torii was running; restart torii with \
         the new key"
    )]
    MasterKeyChanged,
    #[error("the secret of account {0} cannot be opened")]
    SecretUnopened(i64),
    #[error("a copy can be made of a SQLite database only")]
    NoCopy,
    #[error("cannot write the copy: {0}")]
    Copy(std::io::Error),
    #[error("the database holds none of torii's tables")]
    NoTables,
    #[error("the database gave no answer to the commit, so the change may have been made")]
    CommitUnanswered,
    #[error("the account has no secret; {}", .0.without_secret())]
    NoSecret(AccountKind),
    #[error("the new order must name each of the provider's accounts exactly once")]
    AccountOrder,
    #[error("stored provider list is not valid")]
    ProviderList(#[from] serde_json::Error),
    #[error("stored limit list is not valid")]
    LimitList,
    #[error("limits need a ceiling above 0 and one rule for each window and metric")]
    InvalidLimits,
}

// Written out, as `#[from]` would make the cause a source too, and the message,
// which holds its words, would be printed with them twice.
impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> StoreError {
        StoreError::Sqlite(error)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> StoreError {
        StoreError::Copy(error)
    }
}

impl StoreError {
    /// Whether the same call may work later: true for everything but an error
    /// about the row that was given or a panic over it, so that no outage,
    /// known or not, costs a row.
    pub fn is_temporary(&self) -> bool {
        match self {
            StoreError::Sqlite(error) => !sqlite::is_about_the_row(error),
            StoreError::Postgres(error) => !postgres::is_about_the_row(error),
            StoreError::Panicked => false,
            _ => true,
        }
    }
}

#[derive(Clone)]
pub struct Store {
    backend: Arc<Backend>,
    /// Usage rows not yet stored. Its writer ends with the last clone.
    queue: Arc<queue::Queue>,
    /// The turns of the reports.
    reports: Arc<Semaphore>,
    /// How long a report waits for one; only tests change it.
    report_wait: Duration,
}

/// Where the data is kept.
enum Backend {
    Sqlite(sqlite::Sqlite),
    Postgres(postgres::Postgres),
}

impl Store {
    /// Opens the database at `path`, first creating it readable by its owner
    /// only. SQLite gives its journal files the same mode.
    pub async fn open(path: &Path) -> Result<Store, StoreError> {
        let db = sqlite::Sqlite::open(path).await?;
        Ok(Store::over(Backend::Sqlite(db)))
    }

    pub async fn open_in_memory() -> Result<Store, StoreError> {
        let db = sqlite::Sqlite::open_in_memory().await?;
        Ok(Store::over(Backend::Sqlite(db)))
    }

    /// Opens the database on a PostgreSQL server, first bringing its schema up
    /// to date.
    pub async fn connect(target: PgTarget) -> Result<Store, StoreError> {
        let db = postgres::Postgres::connect(target).await?;
        Ok(Store::over(Backend::Postgres(db)))
    }

    /// `connect` to a database that is torii's already: in any other one,
    /// nothing is made.
    pub async fn connect_existing(target: PgTarget) -> Result<Store, StoreError> {
        let db = postgres::Postgres::connect_existing(target).await?;
        Ok(Store::over(Backend::Postgres(db)))
    }

    fn over(backend: Backend) -> Store {
        let backend = Arc::new(backend);
        Store {
            queue: Arc::new(queue::Queue::over(backend.clone())),
            backend,
            reports: reports::turns(),
            report_wait: reports::TURN_WAIT,
        }
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::{Connection, ffi};

    use super::StoreError;

    fn code(code: i32) -> StoreError {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
    }

    #[test]
    fn only_an_error_about_the_row_itself_is_not_temporary() {
        let of_the_row = [
            code(ffi::SQLITE_CONSTRAINT),
            code(ffi::SQLITE_CONSTRAINT_NOTNULL),
            code(ffi::SQLITE_CONSTRAINT_TRIGGER),
            code(ffi::SQLITE_MISMATCH),
            code(ffi::SQLITE_TOOBIG),
            StoreError::Sqlite(rusqlite::Error::ToSqlConversionFailure("bad".into())),
            StoreError::Sqlite(rusqlite::Error::IntegralValueOutOfRange(0, 1)),
        ];
        for error in of_the_row {
            assert!(!error.is_temporary(), "{error:?}");
        }
        let outages = [
            ffi::SQLITE_BUSY,
            ffi::SQLITE_LOCKED,
            ffi::SQLITE_FULL,
            ffi::SQLITE_IOERR,
            ffi::SQLITE_READONLY,
            ffi::SQLITE_CANTOPEN,
            ffi::SQLITE_NOMEM,
            ffi::SQLITE_CORRUPT,
            ffi::SQLITE_ERROR,
        ];
        let others = [StoreError::Cancelled, StoreError::Poisoned];
        for error in outages.map(code).into_iter().chain(others) {
            assert!(error.is_temporary(), "{error:?}");
        }
    }

    #[test]
    fn a_refusing_trigger_is_a_constraint_of_the_row() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE t (a);
             CREATE TRIGGER refuse BEFORE INSERT ON t BEGIN SELECT RAISE(FAIL, 'no'); END;",
        )
        .unwrap();

        let error = conn.execute("INSERT INTO t VALUES (1)", []).unwrap_err();

        let code = error.sqlite_error().unwrap().extended_code.get();
        assert_eq!(code, ffi::SQLITE_CONSTRAINT_TRIGGER);
        assert!(!StoreError::Sqlite(error).is_temporary());
    }
}
