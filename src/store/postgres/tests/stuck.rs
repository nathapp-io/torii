//! Calls that get no answer must cost the pool nothing.

use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future::join_all;
use futures_util::{StreamExt, stream};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};

use super::*;
use crate::testlink::Link;

/// A test database, the options that reach it directly and a link to its
/// server.
async fn linked() -> Option<(TestDb, PgConnectOptions, Link)> {
    let db = TestDb::temporary().await;
    let PgTarget(options) = db.target()?;
    let server = format!("{}:{}", options.get_host(), options.get_port());
    let server = tokio::net::lookup_host(server).await.unwrap().next();
    let link = Link::start(server.unwrap()).await;
    Some((db, options, link))
}

/// Holds the ledger against every other connection until rolled back.
async fn lock_ledger(conn: &mut PgConnection) {
    sqlx::raw_sql("BEGIN; LOCK TABLE ledger IN ACCESS EXCLUSIVE MODE")
        .execute(conn)
        .await
        .unwrap();
}

#[tokio::test]
async fn writes_held_up_by_a_lock_leave_the_pool_for_other_calls() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let limits = Limits {
        connections: LIMITS.connections,
        connection_wait: Duration::from_secs(4),
        // So that a busy connection given back would keep its place for the
        // rest of the test, and the pool would run out.
        ping: Duration::from_secs(60),
        ..SHORT
    };
    let store = store_within(db.target().unwrap(), limits).await.unwrap();
    let (_, key) = store.create_key("a", None).await.unwrap();
    let mut other = PgConnection::connect_with(&options).await.unwrap();
    lock_ledger(&mut other).await;
    let queued_rows = 5;
    (0..queued_rows).for_each(|_| store.record(queued("").row));

    // More writes than the pool has places, but only a few at once: torii
    // writes from its queue's one task.
    let writes = stream::iter(0..14).map(|n| {
        let store = store.clone();
        async move { store.backend.insert_rows(&[queued(&format!("x{n}"))]).await }
    });
    let all_written = AtomicBool::new(false);
    let writing = async {
        let written = writes.buffer_unordered(3).collect::<Vec<_>>().await;
        all_written.store(true, Ordering::SeqCst);
        written
    };
    let meanwhile = async {
        // While the writes wait, and the queue goes on retrying.
        while !all_written.load(Ordering::SeqCst) {
            assert!(store.find_key(&key).await.unwrap().is_some());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let (written, ()) = tokio::join!(writing, meanwhile);
    assert_eq!(written.len(), 14);

    for result in written {
        assert!(
            matches!(result, Err(StoreError::Unavailable(_))),
            "{result:?}"
        );
    }
    assert!(!store.flush(Duration::from_secs(2)).await);
    assert!(store.find_key(&key).await.unwrap().is_some());
    sqlx::raw_sql("ROLLBACK").execute(&mut other).await.unwrap();
    assert!(store.flush(Duration::from_secs(30)).await);
    // Until no write holds or awaits the ledger, so that one given up on has
    // arrived late, if one still could.
    let writing = "SELECT COUNT(*) FROM pg_locks \
                   WHERE relation = 'ledger'::regclass AND pid <> pg_backend_pid()";
    until(async || db.rows(writing).await[0][0].int() == Some(0)).await;
    let count = db.rows("SELECT COUNT(*) FROM ledger").await;
    assert_eq!(count[0][0].int(), Some(queued_rows));
}

#[tokio::test]
async fn calls_on_a_frozen_path_are_given_up_and_their_connections_closed() {
    let Some((db, _, link)) = linked().await else {
        return;
    };
    let target = db.target_through(link.address()).unwrap();
    let store = store_within(target, SHORT).await.unwrap();
    let calls = |n| join_all((0..n).map(|_| store.list_keys()));

    // More rounds than the pool has places, so that a place kept by a dead
    // connection in each would leave none.
    for round in 0..=SHORT.connections {
        // So that a connection is back in the pool, idle, when its path stops:
        // a call then waits on it, not on a new one.
        until(async || idle(&store) > 0).await;
        link.freeze();
        for result in calls(8).await {
            assert!(
                matches!(result, Err(StoreError::Unavailable(_))),
                "{result:?}"
            );
        }
        link.restore();

        let started = Instant::now();
        while store.list_keys().await.is_err() {
            let took = started.elapsed();
            assert!(took < Duration::from_secs(20), "round {round}: {took:?}");
        }
    }
}

#[tokio::test]
async fn a_connection_whose_return_gets_no_answer_frees_its_place() {
    let Some((db, _, link)) = linked().await else {
        return;
    };
    let target = db.target_through(link.address()).unwrap();
    let limits = Limits {
        connections: 1,
        // Longer than the return may take, so that the call waits it out.
        connection_wait: Duration::from_secs(5),
        call: Duration::from_secs(8),
        ping: Duration::from_millis(1500),
        ..SHORT
    };
    let store = store_within(target, limits).await.unwrap();
    store.list_keys().await.unwrap();
    // Before the ping of the returned connection is answered.
    link.freeze();
    link.restore();

    let after = store.list_keys().await;

    assert!(after.is_ok(), "{after:?}");
}

#[tokio::test]
async fn an_idle_connection_that_does_not_answer_is_replaced_within_the_call() {
    let Some((db, _, link)) = linked().await else {
        return;
    };
    let target = db.target_through(link.address()).unwrap();
    let limits = Limits {
        connections: 1,
        connection_wait: Duration::from_secs(5),
        call: Duration::from_secs(8),
        idle_before_ping: Duration::from_millis(100),
        ping: Duration::from_millis(1500),
        ..SHORT
    };
    let store = store_within(target, limits).await.unwrap();
    store.list_keys().await.unwrap();
    until(async || idle(&store) == 1).await;
    // Idle for long enough to be pinged.
    tokio::time::sleep(limits.idle_before_ping * 3).await;
    link.freeze();
    link.restore();

    let after = store.list_keys().await;

    assert!(after.is_ok(), "{after:?}");
}

#[tokio::test]
async fn callers_that_leave_mid_call_leave_the_pool_usable() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    // The last call waits behind three rounds of held calls.
    let limits = Limits {
        connection_wait: Duration::from_secs(10),
        call: Duration::from_secs(12),
        ..SHORT
    };
    let store = store_within(db.target().unwrap(), limits).await.unwrap();
    let (_, key) = store.create_key("a", None).await.unwrap();
    let mut other = PgConnection::connect_with(&options).await.unwrap();
    lock_ledger(&mut other).await;

    for _ in 0..limits.connections * 3 {
        // From within a day, whose rows are read from the ledger.
        let of = [(Scope::Key(1), UNIX_EPOCH + Duration::from_millis(1))];
        let call = store.totals(&of);
        let left = tokio::time::timeout(Duration::from_millis(50), call).await;
        assert!(left.is_err(), "the call was not held up");
    }
    // The ledger is still locked.
    let next = store.find_key(&key).await;

    assert!(next.is_ok(), "{:?}", next.err());
}

#[tokio::test]
async fn a_cut_path_is_unavailable_until_it_is_restored() {
    let Some((db, _, link)) = linked().await else {
        return;
    };
    let target = db.target_through(link.address()).unwrap();
    let store = store_within(target, SHORT).await.unwrap();

    link.cut();
    let cut = store.list_keys().await;
    link.restore();
    let restored = store.list_keys().await;

    assert!(matches!(cut, Err(StoreError::Unavailable(_))), "{cut:?}");
    assert!(restored.is_ok(), "{restored:?}");
}
