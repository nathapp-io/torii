//! The SQLite backend. It is given plain values and returns plain rows; the
//! rules about them are in the modules above.

mod accounts;
mod attempts;
mod check;
mod copy;
mod keys;
mod ledger;
mod parallel;
mod projects;
mod prune;
mod refreshes;
mod refusals;
mod requests;
mod reset;
mod rotate;
mod schema;
mod uncounted;

use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::Connection;
use tokio::task::JoinError;

use super::StoreError;
use super::outage::Trouble;
pub(crate) use copy::{check_value, copy_database, is_sound};
#[cfg(test)]
pub(super) use ledger::{DIALECT, TOTALS};
#[cfg(test)]
pub(super) use schema::MIGRATIONS;
#[cfg(test)]
pub(super) use uncounted::UNCOUNTED;

const DB_FILE_MODE: u32 = 0o600;
/// How long a statement waits for another's lock.
const BUSY_WAIT: Duration = Duration::from_secs(5);

/// One connection, which one call at a time holds.
#[derive(Clone)]
pub(super) struct Sqlite {
    conn: Arc<Mutex<Connection>>,
}

impl Sqlite {
    pub(super) async fn open(path: &Path) -> Result<Sqlite, StoreError> {
        let path = path.to_path_buf();
        blocking(move || {
            create_private(&path).map_err(StoreError::Create)?;
            Sqlite::prepare(Connection::open(path)?)
        })
        .await
    }

    pub(super) async fn open_in_memory() -> Result<Sqlite, StoreError> {
        blocking(|| Sqlite::prepare(Connection::open_in_memory()?)).await
    }

    fn prepare(mut conn: Connection) -> Result<Sqlite, StoreError> {
        conn.busy_timeout(BUSY_WAIT)?;
        // An in-memory database ignores this and stays in `memory` mode.
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        schema::migrate(&mut conn)?;
        Ok(Sqlite {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.conn.lock().map_err(|_| StoreError::Poisoned)
    }

    /// Runs `work` on the blocking pool, holding the connection.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let db = self.clone();
        blocking(move || work(&mut *db.lock()?)).await
    }

    /// `run` for what is written again and again in the background. It does not
    /// wait for another's lock, and fails then: the connection is shared, and
    /// every other call, those of requests too, would wait with it.
    async fn run_at_once<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.run(move |conn| {
            conn.busy_timeout(Duration::ZERO)?;
            let done = work(conn);
            conn.busy_timeout(BUSY_WAIT)?;
            done
        })
        .await
    }
}

/// A panic in `work` is `Poisoned`; the lock it held is poisoned with it.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(unfinished(error)))
}

/// Why a task gave no result.
fn unfinished(error: JoinError) -> StoreError {
    if error.is_panic() {
        StoreError::Poisoned
    } else {
        StoreError::Cancelled
    }
}

fn create_private(path: &Path) -> std::io::Result<()> {
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(DB_FILE_MODE)
        .open(path);
    match created {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// Whether `error` is about the values that were sent: a broken constraint, a
/// wrong type, too large, or a value that could not be converted.
pub(super) fn is_about_the_row(error: &rusqlite::Error) -> bool {
    use rusqlite::Error as Sql;
    use rusqlite::ErrorCode::{ConstraintViolation, TooBig, TypeMismatch};
    let value_not_converted = matches!(
        error,
        Sql::ToSqlConversionFailure(_)
            | Sql::FromSqlConversionFailure(..)
            | Sql::IntegralValueOutOfRange(..)
            | Sql::InvalidColumnType(..)
    );
    let refused_by_sqlite = matches!(
        error.sqlite_error_code(),
        Some(ConstraintViolation | TypeMismatch | TooBig)
    );
    value_not_converted || refused_by_sqlite
}

/// Why `error` says that the database cannot be used for now, if it does:
/// locked by another, not to be opened or written, a full disk or a failed
/// read.
pub(super) fn trouble(error: &rusqlite::Error) -> Option<Trouble> {
    use rusqlite::ErrorCode as Code;
    Some(match error.sqlite_error_code()? {
        Code::DatabaseBusy | Code::DatabaseLocked => Trouble::Busy,
        Code::CannotOpen => Trouble::CannotOpen,
        Code::DiskFull => Trouble::DiskFull,
        Code::ReadOnly => Trouble::ReadOnly,
        Code::SystemIoFailure => Trouble::Io,
        _ => return None,
    })
}

/// Whether `error` is a UNIQUE constraint violation.
fn is_unique_violation(error: &rusqlite::Error) -> bool {
    error
        .sqlite_error()
        .is_some_and(|e| e.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
}

/// `duplicate` for a UNIQUE violation, else the error itself.
fn duplicate_or(error: rusqlite::Error, duplicate: StoreError) -> StoreError {
    if is_unique_violation(&error) {
        duplicate
    } else {
        error.into()
    }
}

/// The connection itself, for tests that look at or damage what is stored.
#[cfg(test)]
impl super::Store {
    pub(super) fn conn(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        match &*self.backend {
            super::Backend::Sqlite(db) => db.lock(),
            super::Backend::Postgres(_) => panic!("not a SQLite store"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_cancelled_task_is_not_reported_as_poisoned() {
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();

        let error = unfinished(task.await.unwrap_err());

        assert!(matches!(error, StoreError::Cancelled), "{error}");
        assert!(error.is_temporary());
    }
}
