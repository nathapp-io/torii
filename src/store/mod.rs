//! SQLite store for gateway keys, provider accounts and the usage ledger.

mod accounts;
mod keys;
mod ledger;

use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, TransactionBehavior};

pub use accounts::{Account, AccountKind};
pub use keys::GatewayKey;
pub use ledger::{GroupBy, LedgerRow, ReportRow, Totals, cost};

const DB_FILE_MODE: u32 = 0o600;

/// Schema changes in order; entry `n` brings the database to `user_version` n+1.
/// Append only: released entries never change.
const MIGRATIONS: &[&str] = &[
    // 1: gateway keys and provider accounts
    "CREATE TABLE gateway_keys (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        label     TEXT    NOT NULL UNIQUE,
        hash      BLOB    NOT NULL UNIQUE,
        providers TEXT,
        enabled   INTEGER NOT NULL DEFAULT 1
    );
    CREATE TABLE accounts (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        provider        TEXT    NOT NULL,
        name            TEXT    NOT NULL,
        kind            TEXT    NOT NULL,
        secret          BLOB    NOT NULL,
        position        INTEGER NOT NULL,
        enabled         INTEGER NOT NULL DEFAULT 1,
        disabled_reason TEXT,
        UNIQUE (provider, name)
    );",
    // 2: the usage ledger
    "CREATE TABLE ledger (
        id                 INTEGER PRIMARY KEY AUTOINCREMENT,
        at                 INTEGER NOT NULL,
        key_id             INTEGER NOT NULL,
        tag                TEXT,
        provider           TEXT    NOT NULL,
        account_id         INTEGER,
        wire               TEXT    NOT NULL,
        model              TEXT,
        status             INTEGER NOT NULL,
        latency_ms         INTEGER NOT NULL,
        completed          INTEGER NOT NULL,
        input_tokens       INTEGER,
        output_tokens      INTEGER,
        cache_read_tokens  INTEGER,
        cache_write_tokens INTEGER,
        cost_usd           REAL
    );
    CREATE INDEX ledger_by_key ON ledger (key_id, at);
    CREATE INDEX ledger_by_time ON ledger (at);",
    // 3: each key's limit rules, as JSON; NULL when it has none. The limit
    // check reads the ledger through `ledger_by_key` (key_id, at) of step 2.
    "ALTER TABLE gateway_keys ADD COLUMN limits TEXT;",
];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("cannot create the database file: {0}")]
    Create(#[source] std::io::Error),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("the database lock is poisoned by an earlier panic")]
    Poisoned,
    #[error("database schema version {0} is not supported by this build")]
    NewerSchema(i64),
    #[error("a key with that label already exists")]
    DuplicateLabel,
    #[error("that provider already has an account with that name")]
    DuplicateAccount,
    #[error("no such account")]
    NoSuchAccount,
    #[error("the new order must name each of the provider's accounts exactly once")]
    AccountOrder,
    #[error("stored provider list is not valid")]
    ProviderList(#[from] serde_json::Error),
    #[error("stored limit list is not valid")]
    LimitList,
    #[error("limits need a ceiling above 0 and one rule for each window and metric")]
    InvalidLimits,
}

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    /// Opens the database at `path`, first creating it readable by its owner
    /// only. SQLite gives its journal files the same mode.
    pub fn open(path: &Path) -> Result<Store, StoreError> {
        create_private(path).map_err(StoreError::Create)?;
        Store::prepare(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Store, StoreError> {
        Store::prepare(Connection::open_in_memory()?)
    }

    fn prepare(mut conn: Connection) -> Result<Store, StoreError> {
        // An in-memory database ignores this and stays in `memory` mode.
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        migrate(&mut conn)?;
        Ok(Store {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.conn.lock().map_err(|_| StoreError::Poisoned)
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

fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    // Immediate, so two processes opening at once cannot both apply a step.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let pending = usize::try_from(version)
        .ok()
        .and_then(|applied| MIGRATIONS.get(applied..))
        .ok_or(StoreError::NewerSchema(version))?;
    for (sql, next) in pending.iter().zip(version + 1..) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", next)?;
    }
    tx.commit()?;
    Ok(())
}

/// Whether `error` is a UNIQUE constraint violation.
fn is_unique_violation(error: &rusqlite::Error) -> bool {
    error
        .sqlite_error()
        .is_some_and(|e| e.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn pragma<T: rusqlite::types::FromSql>(store: &Store, name: &str) -> T {
        let conn = store.conn().unwrap();
        conn.pragma_query_value(None, name, |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn migrations_are_idempotent() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");

        let first = Store::open(&path).unwrap();
        let (key, _) = first.create_key("kept", None).unwrap();
        let version: i64 = pragma(&first, "user_version");
        drop(first);
        let second = Store::open(&path).unwrap();

        assert_eq!(version, MIGRATIONS.len() as i64);
        assert_eq!(pragma::<i64>(&second, "user_version"), version);
        assert_eq!(second.list_keys().unwrap(), vec![key]);
    }

    #[test]
    fn database_files_are_readable_by_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let store = Store::open(&tmp.path().join("gateway.db")).unwrap();
        store.create_key("a", None).unwrap();

        for name in ["gateway.db", "gateway.db-wal"] {
            let metadata = std::fs::metadata(tmp.path().join(name)).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600, "{name}");
        }
    }

    #[test]
    fn a_database_that_cannot_be_created_is_an_error() {
        let tmp = TempDir::new().unwrap();

        let result = Store::open(&tmp.path().join("absent/gateway.db"));

        assert!(matches!(result, Err(StoreError::Create(_))));
    }

    #[test]
    fn file_store_uses_wal() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(&tmp.path().join("gateway.db")).unwrap();

        assert_eq!(pragma::<String>(&store, "journal_mode"), "wal");
    }

    #[test]
    fn a_database_from_a_newer_version_is_refused() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");
        let store = Store::open(&path).unwrap();
        store
            .conn()
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        drop(store);

        let result = Store::open(&path);

        assert!(matches!(result, Err(StoreError::NewerSchema(99))));
    }

    #[test]
    fn poisoned_lock_is_an_error_not_a_panic() {
        let store = Store::open_in_memory().unwrap();
        let clone = store.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = clone.conn().unwrap();
            panic!("poison the lock");
        })
        .join();

        assert!(panicked.is_err());
        assert!(matches!(store.list_keys(), Err(StoreError::Poisoned)));
    }
}
