//! Two reports run at once, on either database.

use std::sync::mpsc;
use std::time::UNIX_EPOCH;

use super::*;
use crate::testdb::TestDb;

/// Keeps reports from ending until the returned function is called: on
/// SQLite the store's one connection is held, on PostgreSQL the ledger.
async fn hold_reports(db: &TestDb, store: &Store) -> impl AsyncFnOnce() {
    let (release, released) = mpsc::channel::<()>();
    let (server, file) = if db.is_postgres() {
        let mut held = db.hold_writes("ledger").await;
        let sql = "LOCK TABLE ledger IN ACCESS EXCLUSIVE MODE";
        held.execute(sql).await;
        (Some(held), None)
    } else {
        let (locked, is_locked) = mpsc::channel();
        let store = store.clone();
        let holder = std::thread::spawn(move || {
            let _connection = store.conn().unwrap();
            locked.send(()).unwrap();
            released.recv().unwrap();
        });
        is_locked.recv().unwrap();
        (None, Some(holder))
    };
    async move || {
        if let Some(held) = server {
            held.release().await;
        }
        if let Some(holder) = file {
            release.send(()).unwrap();
            holder.join().unwrap();
        }
    }
}

/// Waits until `turns` are left.
async fn until_left(store: &Store, turns: usize) {
    let waited = tokio::time::timeout(Duration::from_secs(30), async {
        while store.reports.available_permits() != turns {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    waited.await.expect("the turns were not taken");
}

#[tokio::test]
async fn two_reports_run_at_once_and_no_more() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let mut hurried = store.clone();
    hurried.report_wait = Duration::from_millis(100);
    assert_eq!(store.reports.available_permits(), 2);
    let release = hold_reports(&db, &store).await;
    let report = || {
        let store = store.clone();
        tokio::spawn(async move { store.report(GroupBy::Key, UNIX_EPOCH).await })
    };

    let first = report();
    until_left(&store, 1).await;
    let second = report();
    until_left(&store, 0).await;
    let third = hurried.report(GroupBy::Key, UNIX_EPOCH).await;
    release().await;

    assert!(matches!(third, Err(StoreError::ReportsBusy)), "{third:?}");
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    hurried.report(GroupBy::Key, UNIX_EPOCH).await.unwrap();
}
