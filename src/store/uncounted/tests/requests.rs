//! The numbers of the requests that are not counted, per scope and start time.

use super::*;

use crate::store::sqlite::UNCOUNTED;
use crate::store::{KeyChange, LedgerRow, Scope, Uncounted};
use crate::usage::Usage;
use crate::wire::Wire;

/// Long enough for every row to be stored.
const SOON: Duration = Duration::from_secs(10);

async fn stored(store: &Store) {
    assert!(store.flush(SOON).await);
}

/// A ledger row of the key at `when`, milliseconds since 1970, that is not
/// marked billable and reports no use at all.
fn row(key_id: i64, when: u64) -> LedgerRow {
    LedgerRow {
        at: at(when),
        key_id,
        project_id: 0,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::AnthropicMessages,
        model: None,
        status: 200,
        latency_ms: 5,
        completed: true,
        usage: Usage::default(),
        cost_usd: None,
        billable: false,
    }
}

/// A row that may be billed and reports no use at all.
fn billable(key_id: i64, when: u64) -> LedgerRow {
    LedgerRow {
        billable: true,
        ..row(key_id, when)
    }
}

/// All four token counts, as a reply that can be counted reports them.
fn counted() -> Usage {
    Usage {
        input: Some(10),
        output: Some(5),
        cache_read: Some(2),
        cache_write: Some(1),
        ..Usage::default()
    }
}

/// The numbers of one scope, from one start time.
async fn uncounted(store: &Store, scope: Scope, since: SystemTime) -> Uncounted {
    let mut got = store.uncounted(&[(scope, since)]).await.unwrap();
    assert_eq!(got.len(), 1);
    got.remove(0)
}

/// The numbers from the queue and from the database, which agree.
async fn both(store: &Store, scope: Scope, since: SystemTime) -> Uncounted {
    let queued = uncounted(store, scope, since).await;
    stored(store).await;
    let got = uncounted(store, scope, since).await;
    assert_eq!(queued, got, "the queue and the database differ");
    got
}

#[tokio::test]
async fn a_billable_row_that_reports_nothing_is_uncounted_for_tokens_and_cost() {
    let (_db, s) = fresh().await;
    s.record(billable(1, 1_000));

    let got = both(&s, Scope::Key(1), at(0)).await;

    assert_eq!(got, Uncounted { tokens: 1, cost: 1 });
}

#[tokio::test]
async fn a_billable_row_with_token_counts_is_uncounted_for_cost_only() {
    let (_db, s) = fresh().await;
    s.record(LedgerRow {
        usage: counted(),
        ..billable(1, 1_000)
    });

    let got = both(&s, Scope::Key(1), at(0)).await;

    assert_eq!(got, Uncounted { tokens: 0, cost: 1 });
}

#[tokio::test]
async fn a_billable_row_with_a_cost_is_uncounted_for_tokens_only() {
    let (_db, s) = fresh().await;
    s.record(LedgerRow {
        cost_usd: Some(0.25),
        ..billable(1, 1_000)
    });

    let got = both(&s, Scope::Key(1), at(0)).await;

    assert_eq!(got, Uncounted { tokens: 1, cost: 0 });
}

#[tokio::test]
async fn a_row_that_may_not_be_billed_is_uncounted_for_nothing() {
    let (_db, s) = fresh().await;
    s.record(row(1, 1_000));

    let got = both(&s, Scope::Key(1), at(0)).await;

    assert_eq!(got, Uncounted { tokens: 0, cost: 0 });
}

#[tokio::test]
async fn a_row_from_before_the_time_of_the_scope_is_not_counted() {
    let (_db, s) = fresh().await;
    s.record(billable(1, 1_000));
    s.record(billable(1, 3_000));

    let got = both(&s, Scope::Key(1), at(2_000)).await;

    assert_eq!(got, Uncounted { tokens: 1, cost: 1 });
}

#[tokio::test]
async fn a_row_at_the_time_of_the_scope_is_counted() {
    let (_db, s) = fresh().await;
    s.record(billable(1, 2_000));

    let got = both(&s, Scope::Key(1), at(2_000)).await;

    assert_eq!(got, Uncounted { tokens: 1, cost: 1 });
}

#[tokio::test]
async fn a_row_that_still_waits_in_the_queue_is_counted() {
    let (db, s) = fresh().await;
    let ledger = db.hold_ledger().await;
    s.record(billable(1, 1_000));

    let waiting = uncounted(&s, Scope::Key(1), at(0)).await;
    let rows = db.rows("SELECT COUNT(*) FROM ledger").await;
    ledger.release().await;
    stored(&s).await;

    assert_eq!(rows[0][0].int(), Some(0));
    assert_eq!(waiting, Uncounted { tokens: 1, cost: 1 });
}

#[tokio::test]
async fn a_row_is_counted_once_after_it_is_stored() {
    let (_db, s) = fresh().await;
    s.record(billable(1, 1_000));
    let queued = uncounted(&s, Scope::Key(1), at(0)).await;

    stored(&s).await;

    let once = uncounted(&s, Scope::Key(1), at(0)).await;
    let again = uncounted(&s, Scope::Key(1), at(0)).await;
    let expected = Uncounted { tokens: 1, cost: 1 };
    assert_eq!((queued, once, again), (expected, expected, expected));
}

#[tokio::test]
async fn a_project_counts_the_requests_of_every_key_in_it() {
    let (_db, s) = fresh().await;
    let app = s.create_project("app", None, &[]).await.unwrap().id;
    let away = s.create_project("away", None, &[]).await.unwrap().id;
    let mut keys = Vec::new();
    for (project, label) in [("app", "a"), ("app", "b"), ("away", "c")] {
        let made = s.create_key_in(project, label, None, &[]).await.unwrap();
        keys.push(made.0.id);
    }
    for (key, project) in keys.into_iter().zip([app, app, away]) {
        s.record(LedgerRow {
            project_id: project,
            ..billable(key, 1_000)
        });
    }

    let got = both(&s, Scope::Project(app), at(0)).await;

    assert_eq!(got, Uncounted { tokens: 2, cost: 2 });
}

/// A key that is moved takes the row that waits along. The move is made before
/// the row is recorded: SQLite locks the whole database against writers while
/// the ledger is held, so a move cannot be made in between there, as
/// `a_key_moved_while_its_row_waits_takes_it_along` does on a server.
#[tokio::test]
async fn a_key_that_was_moved_takes_the_row_that_still_waits_with_it() {
    let (db, s) = fresh().await;
    let app = s.create_project("app", None, &[]).await.unwrap().id;
    let away = s.create_project("away", None, &[]).await.unwrap().id;
    let (key, _) = s.create_key_in("app", "a", None, &[]).await.unwrap();
    // The request arrived while the key was in `app`, and the key was moved
    // before its row was stored: the row it left still names `app`.
    let moved = KeyChange {
        project: Some("away".to_string()),
        ..KeyChange::default()
    };
    s.edit_key(key.id, moved).await.unwrap();
    let ledger = db.hold_ledger().await;
    s.record(LedgerRow {
        project_id: app,
        ..billable(key.id, 1_000)
    });

    let in_app = uncounted(&s, Scope::Project(app), at(0)).await;
    let in_away = uncounted(&s, Scope::Project(away), at(0)).await;
    ledger.release().await;
    stored(&s).await;
    let after_app = uncounted(&s, Scope::Project(app), at(0)).await;
    let after_away = uncounted(&s, Scope::Project(away), at(0)).await;

    assert_eq!(in_app, Uncounted::default());
    assert_eq!(in_away, Uncounted { tokens: 1, cost: 1 });
    assert_eq!((after_app, after_away), (in_app, in_away));
}

/// The same, with the move made while the row still waits: a server holds the
/// ledger alone against writers, so the key can be moved in between.
#[tokio::test]
async fn a_key_moved_while_its_row_waits_takes_it_along() {
    let (db, s) = fresh().await;
    if !db.is_postgres() {
        return;
    }
    let app = s.create_project("app", None, &[]).await.unwrap().id;
    let away = s.create_project("away", None, &[]).await.unwrap().id;
    let (key, _) = s.create_key_in("app", "a", None, &[]).await.unwrap();
    let ledger = db.hold_ledger().await;
    s.record(LedgerRow {
        project_id: app,
        ..billable(key.id, 1_000)
    });
    let moved = KeyChange {
        project: Some("away".to_string()),
        ..KeyChange::default()
    };
    s.edit_key(key.id, moved).await.unwrap();

    let in_app = uncounted(&s, Scope::Project(app), at(0)).await;
    let in_away = uncounted(&s, Scope::Project(away), at(0)).await;
    ledger.release().await;
    stored(&s).await;
    let after_app = uncounted(&s, Scope::Project(app), at(0)).await;
    let after_away = uncounted(&s, Scope::Project(away), at(0)).await;

    assert_eq!(in_app, Uncounted::default());
    assert_eq!(in_away, Uncounted { tokens: 1, cost: 1 });
    assert_eq!((after_app, after_away), (in_app, in_away));
}

#[tokio::test]
async fn the_results_follow_the_order_of_the_pairs() {
    let (_db, s) = fresh().await;
    s.record(billable(1, 1_000));
    s.record(billable(1, 1_000));
    s.record(LedgerRow {
        usage: counted(),
        ..billable(2, 1_000)
    });
    let of = [(Scope::Key(2), at(0)), (Scope::Key(1), at(0))];

    let queued = s.uncounted(&of).await.unwrap();
    stored(&s).await;
    let got = s.uncounted(&of).await.unwrap();

    assert_eq!(queued, got);
    assert_eq!(
        got,
        [
            Uncounted { tokens: 0, cost: 1 },
            Uncounted { tokens: 2, cost: 2 }
        ]
    );
    assert!(s.uncounted(&[]).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_row_stored_and_not_yet_confirmed_is_counted_once() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    let store = Store::open(&path).await.unwrap();
    let mut other = rusqlite::Connection::open(&path).unwrap();
    let lock = other
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    store.record(billable(1, 1_000));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let uid = store.queue.waiting_for(&[Scope::Key(1)])[0].0.clone();

    // The row reaches the database while it is still in the queue: nothing
    // awaits between the commit and the copy of the queue.
    lock.execute(
        "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed,
             billable, uid)
         VALUES (1000, 1, 'prov', 'anthropic-messages', 200, 5, 1, 1, ?1)",
        [uid],
    )
    .unwrap();
    lock.commit().unwrap();

    // Cross several SQL batches, with distinct answers on either side of
    // each boundary. The uid is excluded in every batch while still queued.
    let of: Vec<_> = (0..1001)
        .map(|n| match n % 3 {
            0 => (Scope::Key(1), at(0)),
            1 => (Scope::Key(2), at(0)),
            _ => (Scope::Key(1), at(2000)),
        })
        .collect();
    let expected: Vec<_> = (0..1001)
        .map(|n| {
            if n % 3 == 0 {
                Uncounted { tokens: 1, cost: 1 }
            } else {
                Uncounted { tokens: 0, cost: 0 }
            }
        })
        .collect();
    assert_eq!(store.uncounted(&of).await.unwrap(), expected);
    stored(&store).await;
    assert_eq!(store.uncounted(&of).await.unwrap(), expected);
    let rows: i64 = other
        .query_row("SELECT COUNT(*) FROM ledger", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn sqlite_uncounted_for_a_key_uses_the_key_and_time_index() {
    let store = Store::open_in_memory().await.unwrap();
    let conn = store.conn().unwrap();
    let sql = format!(
        "EXPLAIN QUERY PLAN SELECT {UNCOUNTED} FROM ledger l WHERE l.key_id = 1 AND l.at >= 0"
    );

    let plan: String = conn.query_row(&sql, [], |row| row.get(3)).unwrap();

    assert!(plan.contains("USING INDEX ledger_by_key"), "{plan}");
}

#[tokio::test]
async fn a_row_with_no_mark_in_the_database_is_not_counted() {
    let (db, s) = fresh().await;
    // A row that a version before the mark stored.
    let sqlite = "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed)
         VALUES (1000, 1, 'prov', 'opaque', 200, 1, 1)";
    let postgres = "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed,
             uid)
         VALUES (1000, 1, 'prov', 'opaque', 200, 1, TRUE, 'before-the-mark')";
    db.execute(sqlite, postgres).await;
    // One that is marked, so that a number other than 0 is expected.
    s.record(billable(1, 2_000));

    let got = both(&s, Scope::Key(1), at(0)).await;

    assert_eq!(got, Uncounted { tokens: 1, cost: 1 });
}
