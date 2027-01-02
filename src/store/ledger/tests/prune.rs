//! Letting go of old rows.

use super::*;

/// The key and the time in seconds of each row, in that order.
async fn left(db: &TestDb) -> Vec<(i64, i64)> {
    let rows = db
        .rows("SELECT key_id, at / 1000 FROM ledger ORDER BY key_id, at, id")
        .await;
    rows.iter()
        .map(|row| (row[0].int().unwrap(), row[1].int().unwrap()))
        .collect()
}

#[tokio::test]
async fn old_rows_go_but_for_the_newest_of_each_key() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let rows = [
        (1, 10),
        (1, 20),
        (1, 99),
        (1, 100),
        (2, 30),
        (2, 40),
        (3, 50),
    ];
    for (key, seconds) in rows {
        store.record(row(key, seconds));
    }
    stored(&store).await;

    let gone = store.prune_ledger(at(100), 1000).await.unwrap();

    assert_eq!(gone, 4);
    assert_eq!(left(&db).await, [(1, 100), (2, 40), (3, 50)]);
    assert_eq!(store.prune_ledger(at(100), 1000).await.unwrap(), 0);
}

#[tokio::test]
async fn no_more_than_asked_for_go_at_once_and_the_oldest_first() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    // The kept ones, which are the oldest, do not use up the number.
    for key in 10..15 {
        store.record(row(key, 1));
    }
    for seconds in [40, 20, 30, 10, 50] {
        store.record(row(1, seconds));
    }
    stored(&store).await;

    let first = store.prune_ledger(at(100), 2).await.unwrap();

    assert_eq!(first, 2);
    let mut expected = vec![(1, 30), (1, 40), (1, 50)];
    expected.extend((10..15).map(|key| (key, 1)));
    assert_eq!(left(&db).await, expected);
    assert_eq!(store.prune_ledger(at(100), 2).await.unwrap(), 2);
    assert_eq!(store.prune_ledger(at(100), 2).await.unwrap(), 0);
}

#[tokio::test]
async fn when_a_key_was_last_used_does_not_change() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    store.create_key("a", None).await.unwrap();
    store.record(row(1, 10));
    store.record(row(1, 20));
    stored(&store).await;
    let before = store.last_used().await.unwrap();

    store.prune_ledger(at(100), 1000).await.unwrap();

    assert_eq!(store.last_used().await.unwrap(), before);
    assert_eq!(left(&db).await, [(1, 20)]);
}

/// Requests share the one connection, and would wait with it.
#[tokio::test]
async fn a_sqlite_lock_of_another_program_is_not_waited_for() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    let store = Store::open(&path).await.unwrap();
    let mut other = Connection::open(&path).unwrap();
    let lock = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let started = std::time::Instant::now();

    let pruned = store.prune_ledger(at(100), 1000).await;

    assert!(pruned.unwrap_err().is_unavailable());
    assert!(started.elapsed() < Duration::from_secs(2));
    lock.rollback().unwrap();
    assert_eq!(busy_wait(&store), 5_000);
}

#[tokio::test]
async fn only_one_latest_row_is_kept_when_times_tie() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for _ in 0..3 {
        store.record(row(1, 5));
    }
    stored(&store).await;
    assert_eq!(store.prune_ledger(at(10), 1000).await.unwrap(), 2);
    assert_eq!(db.rows("SELECT id FROM ledger").await[0][0].int(), Some(3));
}
