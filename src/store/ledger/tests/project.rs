//! Totals of a project, whose keys share them.

use rusqlite::{Connection, TransactionBehavior};

use super::*;

/// The ids of a new project and of two new keys in it.
async fn project_of_two(store: &Store) -> (i64, i64, i64) {
    let project = store.create_project("p", None, &[]).await.unwrap().id;
    let mut keys = Vec::new();
    for label in ["a", "b"] {
        let made = store.create_key_in("p", label, None, &[]);
        keys.push(made.await.unwrap().0.id);
    }
    (project, keys[0], keys[1])
}

fn requests(totals: &[Totals]) -> Vec<u64> {
    totals.iter().map(|total| total.requests).collect()
}

#[tokio::test]
async fn queued_rows_count_for_the_project() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let (project, a, b) = project_of_two(&store).await;
    let of = [
        (Scope::Project(project), at(0)),
        (Scope::Key(a), at(0)),
        (Scope::Project(project), at(150)),
        (Scope::Key(b), at(150)),
    ];
    let ledger = db.hold_ledger().await;

    for (key_id, seconds) in [(a, 100), (b, 200)] {
        store.record(LedgerRow {
            project_id: project,
            ..row(key_id, seconds)
        });
    }

    let held = store.totals(&of).await.unwrap();
    ledger.release().await;
    stored(&store).await;
    let after = store.totals(&of).await.unwrap();
    assert_eq!(requests(&held), [2, 1, 1, 1]);
    assert_eq!(held, after);
    // The project's alone, so that no key's rows are copied with them.
    let alone = store.totals(&of[..1]).await.unwrap();
    assert_eq!(requests(&alone), [2]);
}

#[tokio::test]
async fn a_row_stored_and_not_yet_confirmed_counts_once_for_its_project() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    let store = Store::open(&path).await.unwrap();
    let (project, a, _) = project_of_two(&store).await;
    let mut other = Connection::open(&path).unwrap();
    let lock = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    store.record(LedgerRow {
        project_id: project,
        ..row(a, 100)
    });
    let uid = store.queue.waiting_for(&[Scope::Project(project)])[0]
        .0
        .clone();

    // As above: nothing awaits between the commit and the copy of the queue.
    lock.execute(
        "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed, uid)
         VALUES (100000, ?1, 'prov', 'anthropic-messages', 200, 5, 1, ?2)",
        rusqlite::params![a, uid],
    )
    .unwrap();
    lock.commit().unwrap();
    let of = [(Scope::Key(a), at(0)), (Scope::Project(project), at(0))];

    assert_eq!(requests(&store.totals(&of).await.unwrap()), [1, 1]);
    stored(&store).await;
    assert_eq!(requests(&store.totals(&of).await.unwrap()), [1, 1]);
    assert_eq!(count(&other), 1);
}

#[tokio::test]
async fn regression_moved_key_takes_queued_usage() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let (old, key, _) = project_of_two(&store).await;
    let new = store.create_project("away", None, &[]).await.unwrap().id;
    store
        .edit_key(
            key,
            crate::store::KeyChange {
                project: Some("away".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let held = db.hold_ledger().await;
    store.record(LedgerRow {
        project_id: old,
        ..row(key, 100)
    });
    let of = [(Scope::Project(old), at(0)), (Scope::Project(new), at(0))];
    let before = store.totals(&of).await.unwrap();
    let alone = store.totals(&of[1..]).await.unwrap();
    held.release().await;
    stored(&store).await;
    assert_eq!(requests(&before), [0, 1]);
    assert_eq!(requests(&alone), [1]);
    assert_eq!(before, store.totals(&of).await.unwrap());
}

/// As its stored rows, which the keys of no project include.
#[tokio::test]
async fn a_queued_row_of_a_key_that_is_not_there_counts_for_no_project() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let (project, key, _) = project_of_two(&store).await;
    let held = db.hold_ledger().await;
    store.record(LedgerRow {
        project_id: project,
        ..row(key + 1000, 100)
    });
    store.record(row(key, 100));
    let of = [(Scope::Project(project), at(0))];

    let waiting = store.totals(&of).await.unwrap();

    held.release().await;
    stored(&store).await;
    assert_eq!(requests(&waiting), [1]);
    assert_eq!(waiting, store.totals(&of).await.unwrap());
}
