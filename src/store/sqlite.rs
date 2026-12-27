//! The SQLite backend. It is given plain values and returns plain rows; the
//! rules about them are in the modules above.

mod check;
mod ledger;
mod schema;

use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use tokio::task::JoinError;

use super::accounts::{API_KEY_KIND, check_order};
use super::keys::KeyRow;
use super::master::KEY_UNKNOWN;
use super::outage::Trouble;
use super::{Account, AccountKind, StoreError};
#[cfg(test)]
pub(super) use ledger::TOTALS;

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

    pub(super) async fn insert_key(
        &self,
        label: &str,
        hash: [u8; 32],
        providers: Option<String>,
        limits: Option<String>,
    ) -> Result<i64, StoreError> {
        let label = label.to_string();
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO gateway_keys (label, hash, providers, limits)
                 VALUES (?1, ?2, ?3, ?4)",
                params![label, hash, providers, limits],
            )
            .map_err(|error| duplicate_or(error, StoreError::DuplicateLabel))?;
            Ok(conn.last_insert_rowid())
        })
        .await
    }

    /// The key with that hash and its stored limit list, which may fail to be
    /// read on its own.
    pub(super) async fn key_by_hash(
        &self,
        hash: [u8; 32],
    ) -> Result<Option<(KeyRow, rusqlite::Result<Option<String>>)>, StoreError> {
        self.run(move |conn| {
            let found = conn
                .query_row(
                    "SELECT id, label, providers, enabled, limits
                     FROM gateway_keys WHERE hash = ?1",
                    params![hash],
                    |row| Ok((key_row(row)?, row.get(4))),
                )
                .optional()?;
            Ok(found)
        })
        .await
    }

    pub(super) async fn keys(&self) -> Result<Vec<KeyRow>, StoreError> {
        self.run(|conn| {
            let mut statement =
                conn.prepare("SELECT id, label, providers, enabled FROM gateway_keys ORDER BY id")?;
            let rows = statement.query_map([], key_row)?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(super) async fn set_key_enabled(&self, id: i64, enabled: bool) -> Result<bool, StoreError> {
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE gateway_keys SET enabled = ?2 WHERE id = ?1",
                params![id, enabled],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub(super) async fn set_key_limits(
        &self,
        id: i64,
        limits: Option<String>,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE gateway_keys SET limits = ?2 WHERE id = ?1",
                params![id, limits],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub(super) async fn key_limits(&self, id: i64) -> Result<Option<String>, StoreError> {
        self.run(move |conn| {
            let stored: Option<Option<String>> = conn
                .query_row(
                    "SELECT limits FROM gateway_keys WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(stored.flatten())
        })
        .await
    }

    pub(super) async fn insert_account(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
        known_key: bool,
    ) -> Result<Account, StoreError> {
        let (provider, name) = (provider.to_string(), name.to_string());
        let secret = sealed_secret.to_vec();
        self.run(move |conn| {
            // `query_row` discards a failure of an autocommit, so commit explicitly.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if known_key && tx.query_row(KEY_UNKNOWN, [], |row| row.get(0))? {
                return Err(StoreError::MasterKeyUnknown);
            }
            let added = tx
                .query_row(
                    "INSERT INTO accounts (provider, name, kind, secret, position)
                     SELECT ?1, ?2, ?3, ?4, COALESCE(MAX(position) + 1, 0)
                     FROM accounts WHERE provider = ?1
                     RETURNING id, provider, name, kind, position, enabled, disabled_reason",
                    params![provider, name, API_KEY_KIND, secret],
                    account,
                )
                .map_err(|error| duplicate_or(error, StoreError::DuplicateAccount))?;
            tx.commit()?;
            Ok(added)
        })
        .await
    }

    pub(super) async fn accounts(
        &self,
        provider: Option<&str>,
    ) -> Result<Vec<Account>, StoreError> {
        let provider = provider.map(str::to_string);
        self.run(move |conn| {
            let mut statement = conn.prepare(
                "SELECT id, provider, name, kind, position, enabled, disabled_reason
                 FROM accounts WHERE ?1 IS NULL OR provider = ?1
                 ORDER BY provider, position",
            )?;
            let rows = statement.query_map(params![provider], account)?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(super) async fn account_secret(&self, id: i64) -> Result<Option<Vec<u8>>, StoreError> {
        self.run(move |conn| {
            let secret = conn
                .query_row(
                    "SELECT secret FROM accounts WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(secret)
        })
        .await
    }

    pub(super) async fn set_account_enabled(
        &self,
        id: i64,
        enabled: bool,
        reason: Option<&str>,
    ) -> Result<bool, StoreError> {
        let reason = reason.map(str::to_string);
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE accounts SET enabled = ?2, disabled_reason = ?3 WHERE id = ?1",
                params![id, enabled, reason],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub(super) async fn set_account_order(
        &self,
        provider: &str,
        names: &[String],
    ) -> Result<(), StoreError> {
        let (provider, names) = (provider.to_string(), names.to_vec());
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check_order(&names, account_names(&tx, &provider)?)?;
            for (name, position) in names.iter().zip(0_i64..) {
                tx.execute(
                    "UPDATE accounts SET position = ?3 WHERE provider = ?1 AND name = ?2",
                    params![provider, name, position],
                )?;
            }
            tx.commit()?;
            Ok(())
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

fn key_row(row: &Row<'_>) -> rusqlite::Result<KeyRow> {
    Ok(KeyRow {
        id: row.get(0)?,
        label: row.get(1)?,
        providers: row.get(2)?,
        enabled: row.get(3)?,
    })
}

impl FromSql for AccountKind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        AccountKind::from_name(value.as_str()?).ok_or(FromSqlError::InvalidType)
    }
}

fn account(row: &Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get(0)?,
        provider: row.get(1)?,
        name: row.get(2)?,
        kind: row.get(3)?,
        position: row.get(4)?,
        enabled: row.get(5)?,
        disabled_reason: row.get(6)?,
    })
}

fn account_names(conn: &Connection, provider: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn.prepare("SELECT name FROM accounts WHERE provider = ?1")?;
    let rows = statement.query_map(params![provider], |row| row.get(0))?;
    rows.collect()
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
