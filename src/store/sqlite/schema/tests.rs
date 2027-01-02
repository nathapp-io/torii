use super::super::is_unique_violation;
use super::*;
use crate::limits::parse_rule;
use crate::store::{Backend, Scope, Store};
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
async fn a_version_3_database_keeps_its_data_and_gains_the_later_steps() {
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
    let totals = store.totals(&[(Scope::Key(1), UNIX_EPOCH)]).await.unwrap();
    assert_eq!(totals[0].requests, 1);
    assert_eq!(pragma::<i64>(&store, "user_version"), 13);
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
    assert_eq!(mark, "5");
}

#[tokio::test]
async fn a_version_5_database_keeps_its_accounts_and_takes_claims() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    let conn = Connection::open(&path).unwrap();
    for sql in &MIGRATIONS[..5] {
        conn.execute_batch(sql).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO accounts (provider, name, kind, secret, position)
         VALUES ('prov', 'one', 'api_key', x'00', 0);
         PRAGMA user_version = 5;",
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&path).await.unwrap();

    assert_eq!(store.list_accounts(None).await.unwrap().len(), 1);
    assert_eq!(pragma::<i64>(&store, "user_version"), 13);
    assert!(store.claim_refresh(1, "a", 10, 20).await.unwrap());
    assert!(!store.claim_refresh(1, "b", 11, 21).await.unwrap());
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
    newer_database(&path, 14, Some("5")).await;

    assert!(Store::open(&path).await.is_ok());
    assert_eq!(user_version(&path), 14);
}

#[tokio::test]
async fn a_newer_database_marked_incompatible_is_refused() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    newer_database(&path, 14, Some("14")).await;

    assert!(matches!(
        Store::open(&path).await,
        Err(StoreError::NewerSchema(14))
    ));
}

#[tokio::test]
async fn a_newer_database_without_a_readable_mark_is_refused() {
    for oldest in [None, Some("soon")] {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("gateway.db");
        newer_database(&path, 14, oldest).await;

        assert!(
            matches!(Store::open(&path).await, Err(StoreError::NewerSchema(14))),
            "{oldest:?}"
        );
    }
}

#[tokio::test]
async fn a_newer_database_without_the_table_of_the_mark_is_refused() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    newer_database(&path, 14, Some("5")).await;
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE meta").unwrap();
    drop(conn);

    let result = Store::open(&path).await;

    assert!(matches!(result, Err(StoreError::NewerSchema(14))));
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
    newer_database(&path, 14, Some("5")).await;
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

/// The step before the times of keys: what was stored stays, without any.
#[tokio::test]
async fn a_version_8_database_keeps_its_keys_without_times_or_caps() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    let conn = Connection::open(&path).unwrap();
    for sql in &MIGRATIONS[..8] {
        conn.execute_batch(sql).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO gateway_keys (label, hash) VALUES ('app', x'00');
         PRAGMA user_version = 8;",
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&path).await.unwrap();

    let key = store.key_listing().await.unwrap().remove(0);
    assert_eq!((key.label.as_str(), key.enabled), ("app", true));
    assert_eq!((key.created_at, key.expires_at), (None, None));
    assert_eq!(key.parallel, None);
    let mark: String = store
        .conn()
        .unwrap()
        .query_row(
            "SELECT value FROM meta WHERE name = 'oldest_compatible'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mark, "5", "the step alone keeps no version out");
}
