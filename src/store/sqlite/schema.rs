//! The SQLite schema, its steps and the mark of which versions can use it.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::store::StoreError;

/// The mark a database carries: the oldest schema version whose builds can
/// still use it.
const OLDEST_COMPATIBLE: i64 = 4;
// A build must be able to use what it writes itself.
const _: () = assert!(OLDEST_COMPATIBLE as usize <= MIGRATIONS.len());

/// Schema changes in order; entry `n` brings the database to `user_version` n+1.
/// Append only: released entries never change. Steps only add, so that an older
/// version can go on using the database; a step that adds a restriction an older
/// version would ignore must also raise `oldest_compatible`.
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
    // 4: a name for each ledger row that no other row has, and the mark of
    // which versions can use the database
    "ALTER TABLE ledger ADD COLUMN uid TEXT;
    CREATE UNIQUE INDEX ledger_by_uid ON ledger (uid);
    CREATE TABLE meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);
    INSERT INTO meta (name, value) VALUES ('oldest_compatible', '4');",
];

pub(super) fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    // Immediate, so two processes opening at once cannot both apply a step.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let applied = usize::try_from(version).map_err(|_| StoreError::NewerSchema(version))?;
    let Some(pending) = MIGRATIONS.get(applied..) else {
        // A newer version's database: use it as it is, or not at all.
        return if usable_by_this_build(&tx)? {
            Ok(())
        } else {
            Err(StoreError::NewerSchema(version))
        };
    };
    for (sql, next) in pending.iter().zip(version + 1..) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", next)?;
    }
    tx.commit()?;
    Ok(())
}

/// Whether a newer database's mark allows this build. A mark that is missing
/// or cannot be read does not; a database that fails is its own error.
fn usable_by_this_build(conn: &Connection) -> Result<bool, StoreError> {
    let marked: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
        [],
        |row| row.get(0),
    )?;
    if !marked {
        return Ok(false);
    }
    let oldest = conn
        .query_row(
            "SELECT value FROM meta WHERE name = 'oldest_compatible'",
            [],
            |row| {
                let text = row.get_ref(0)?.as_str().ok();
                Ok(text.and_then(|text| text.parse::<usize>().ok()))
            },
        )
        .optional()?
        .flatten();
    Ok(oldest.is_some_and(|oldest| oldest <= MIGRATIONS.len()))
}

#[cfg(test)]
mod tests {
    use super::super::is_unique_violation;
    use super::*;
    use crate::limits::parse_rule;
    use crate::store::{Backend, Store};
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom, Write};
    use std::path::Path;
    use std::time::UNIX_EPOCH;
    use tempfile::TempDir;

    fn pragma<T: rusqlite::types::FromSql>(store: &Store, name: &str) -> T {
        let conn = store.conn().unwrap();
        conn.pragma_query_value(None, name, |row| row.get(0))
            .unwrap()
    }

    #[tokio::test]
    async fn migrations_are_idempotent() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");

        let first = Store::open(&path).await.unwrap();
        let (key, _) = first.create_key("kept", None).await.unwrap();
        let version: i64 = pragma(&first, "user_version");
        drop(first);
        let second = Store::open(&path).await.unwrap();

        assert_eq!(version, MIGRATIONS.len() as i64);
        assert_eq!(pragma::<i64>(&second, "user_version"), version);
        assert_eq!(second.list_keys().await.unwrap(), vec![key]);
    }

    #[tokio::test]
    async fn database_files_are_readable_by_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let store = Store::open(&tmp.path().join("gateway.db")).await.unwrap();
        store.create_key("a", None).await.unwrap();

        for name in ["gateway.db", "gateway.db-wal"] {
            let metadata = std::fs::metadata(tmp.path().join(name)).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600, "{name}");
        }
    }

    #[tokio::test]
    async fn a_database_that_cannot_be_created_is_an_error() {
        let tmp = TempDir::new().unwrap();

        let result = Store::open(&tmp.path().join("absent/gateway.db")).await;

        assert!(matches!(result, Err(StoreError::Create(_))));
    }

    #[tokio::test]
    async fn file_store_uses_wal() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(&tmp.path().join("gateway.db")).await.unwrap();

        assert_eq!(pragma::<String>(&store, "journal_mode"), "wal");
    }

    /// A database as version 3 left it, holding a key with a limit, an account
    /// and a ledger row.
    fn version_3_database(path: &Path) {
        let conn = Connection::open(path).unwrap();
        for sql in &MIGRATIONS[..3] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(
            r#"INSERT INTO gateway_keys (label, hash, limits)
               VALUES ('app', x'00', '[{"window":"day","metric":"requests","ceiling":1.0}]');
               INSERT INTO accounts (provider, name, kind, secret, position)
               VALUES ('prov', 'one', 'api_key', x'00', 0);
               INSERT INTO ledger (at, key_id, provider, account_id, wire, status,
                   latency_ms, completed)
               VALUES (1, 1, 'prov', 1, 'opaque', 200, 1, 1);
               PRAGMA user_version = 3;"#,
        )
        .unwrap();
    }

    /// Drops the store and waits until its database is closed, which the queue's
    /// writer does when it next runs.
    async fn close(store: Store) {
        let backend = store.backend.clone();
        drop(store);
        while std::sync::Arc::strong_count(&backend) > 1 {
            tokio::task::yield_now().await;
        }
    }

    /// A database of this build, then stamped as a later `version` carrying
    /// the compatibility mark `oldest`, or none.
    async fn newer_database(path: &Path, version: i64, oldest: Option<&str>) {
        close(Store::open(path).await.unwrap()).await;
        let conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "user_version", version).unwrap();
        conn.execute("DELETE FROM meta WHERE name = 'oldest_compatible'", [])
            .unwrap();
        if let Some(oldest) = oldest {
            conn.execute(
                "INSERT INTO meta (name, value) VALUES ('oldest_compatible', ?1)",
                [oldest],
            )
            .unwrap();
        }
    }

    fn user_version(path: &Path) -> i64 {
        let conn = Connection::open(path).unwrap();
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    #[tokio::test]
    async fn a_version_3_database_keeps_its_data_and_gains_step_4() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");
        version_3_database(&path);

        let store = Store::open(&path).await.unwrap();

        assert_eq!(store.list_keys().await.unwrap()[0].label, "app");
        assert_eq!(
            store.key_limits(1).await.unwrap(),
            vec![parse_rule("day:requests=1").unwrap()]
        );
        assert_eq!(store.list_accounts(None).await.unwrap().len(), 1);
        let totals = store.totals_for_key(1, &[UNIX_EPOCH]).await.unwrap();
        assert_eq!(totals[0].requests, 1);
        assert_eq!(pragma::<i64>(&store, "user_version"), 4);
    }

    #[tokio::test]
    async fn a_new_database_is_marked_with_the_oldest_compatible_version() {
        let store = Store::open_in_memory().await.unwrap();

        let mark: String = store
            .conn()
            .unwrap()
            .query_row(
                "SELECT value FROM meta WHERE name = 'oldest_compatible'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(mark, OLDEST_COMPATIBLE.to_string());
    }

    #[tokio::test]
    async fn a_ledger_uid_names_one_row_and_may_be_absent() {
        let store = Store::open_in_memory().await.unwrap();
        let insert = |uid: Option<&str>| {
            store.conn().unwrap().execute(
                "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms,
                     completed, uid)
                 VALUES (1, 1, 'prov', 'opaque', 200, 1, 1, ?1)",
                [uid],
            )
        };

        insert(None).unwrap();
        insert(None).unwrap();
        insert(Some("a")).unwrap();

        let error = insert(Some("a")).unwrap_err();
        assert!(is_unique_violation(&error), "{error}");
    }

    #[tokio::test]
    async fn a_newer_database_opens_while_it_is_marked_compatible() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");
        newer_database(&path, 5, Some("4")).await;

        assert!(Store::open(&path).await.is_ok());
        assert_eq!(user_version(&path), 5);
    }

    #[tokio::test]
    async fn a_newer_database_marked_incompatible_is_refused() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");
        newer_database(&path, 5, Some("5")).await;

        assert!(matches!(
            Store::open(&path).await,
            Err(StoreError::NewerSchema(5))
        ));
    }

    #[tokio::test]
    async fn a_newer_database_without_a_readable_mark_is_refused() {
        for oldest in [None, Some("soon")] {
            let tmp = TempDir::new().unwrap();
            let path = tmp.path().join("gateway.db");
            newer_database(&path, 5, oldest).await;

            assert!(
                matches!(Store::open(&path).await, Err(StoreError::NewerSchema(5))),
                "{oldest:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_newer_database_without_the_table_of_the_mark_is_refused() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");
        newer_database(&path, 5, Some("4")).await;
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("DROP TABLE meta").unwrap();
        drop(conn);

        let result = Store::open(&path).await;

        assert!(matches!(result, Err(StoreError::NewerSchema(5))));
    }

    /// Overwrites the page that holds the rows of `meta`.
    fn damage_the_mark(path: &Path) {
        let conn = Connection::open(path).unwrap();
        let number = |sql: &str| {
            let found = conn.query_row(sql, [], |row| row.get::<_, i64>(0));
            u64::try_from(found.unwrap()).unwrap()
        };
        let root = number("SELECT rootpage FROM sqlite_master WHERE name = 'meta'");
        let size = number("PRAGMA page_size");
        // Closing moves every page out of the journal into the file.
        drop(conn);
        let mut file = OpenOptions::new().write(true).open(path).unwrap();
        file.seek(SeekFrom::Start((root - 1) * size)).unwrap();
        file.write_all(&vec![0xff; size as usize]).unwrap();
    }

    #[tokio::test]
    async fn a_damaged_mark_is_a_database_error_not_a_newer_schema() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");
        newer_database(&path, 5, Some("4")).await;
        damage_the_mark(&path);

        let result = Store::open(&path).await;

        assert!(
            matches!(result, Err(StoreError::Sqlite(_))),
            "{:?}",
            result.err()
        );
    }

    #[tokio::test]
    async fn a_panic_during_a_call_poisons_that_call_and_later_ones() {
        let store = Store::open_in_memory().await.unwrap();
        let Backend::Sqlite(db) = &*store.backend else {
            unreachable!("opened as SQLite");
        };

        let first: Result<(), _> = db.run(|_| panic!("poison the lock")).await;

        assert!(matches!(first, Err(StoreError::Poisoned)));
        assert!(matches!(store.list_keys().await, Err(StoreError::Poisoned)));
    }

    #[tokio::test]
    async fn poisoned_lock_is_an_error_not_a_panic() {
        let store = Store::open_in_memory().await.unwrap();
        let clone = store.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = clone.conn().unwrap();
            panic!("poison the lock");
        })
        .join();

        assert!(panicked.is_err());
        assert!(matches!(store.list_keys().await, Err(StoreError::Poisoned)));
    }
}
