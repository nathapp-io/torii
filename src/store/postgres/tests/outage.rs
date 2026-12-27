//! Saying why the pool gave no connection.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::join_all;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::net::TcpListener;

use super::super::why::Why;
use super::*;
use crate::testlink::Link;

/// A server that takes connections and never answers, and how many it took.
async fn silent_server() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let taken = Arc::new(AtomicUsize::new(0));
    let count = taken.clone();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((connection, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            held.push(connection);
        }
    });
    (port, taken)
}

#[tokio::test]
async fn callers_that_ask_together_share_one_attempt() {
    let (port, taken) = silent_server().await;
    let options = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(port)
        .ssl_mode(PgSslMode::Disable);
    let pool = PgPoolOptions::new().connect_lazy_with(options);
    let why = Why::default();
    let ask = || why.ask(&pool, Duration::from_millis(1500));

    let together = join_all((0..8).map(|_| ask())).await;

    for error in together {
        assert!(
            matches!(error, StoreError::Unavailable(Cause::TimedOut)),
            "{error:?}"
        );
    }
    assert_eq!(taken.load(Ordering::SeqCst), 1);
    // The answer is not kept: a later caller learns how things are then.
    ask().await;
    assert_eq!(taken.load(Ordering::SeqCst), 2);
}

/// The attempt goes on when the caller that asked for it has left.
#[tokio::test]
async fn an_attempt_its_caller_left_is_not_answered_from_later() {
    let (port, taken) = silent_server().await;
    let options = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(port)
        .ssl_mode(PgSslMode::Disable);
    let pool = PgPoolOptions::new().connect_lazy_with(options);
    let why = Why::default();
    let within = Duration::from_millis(1500);

    let left = tokio::time::timeout(Duration::from_millis(200), why.ask(&pool, within)).await;
    until(async || why.answered()).await;
    why.ask(&pool, within).await;

    assert!(left.is_err());
    assert_eq!(taken.load(Ordering::SeqCst), 2);
}

/// A connection that is being opened or given back takes a place in the pool,
/// so a full pool does not mean that the server has none to give.
#[tokio::test]
async fn an_outage_is_not_reported_as_no_connection_free_while_places_are_taken() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let server = format!("{}:{}", options.get_host(), options.get_port());
    let server = tokio::net::lookup_host(server).await.unwrap().next();
    let link = Link::start(server.unwrap()).await;
    let limits = Limits {
        connections: 1,
        connection_wait: Duration::from_secs(2),
        ping: Duration::from_secs(5),
        statement: Duration::from_secs(6),
        call: Duration::from_secs(10),
        ..LIMITS
    };
    let target = db.target_through(link.address()).unwrap();
    let store = store_within(target, limits).await.unwrap();
    store.list_keys().await.unwrap();
    // Before the ping of the returned connection is answered: it keeps the
    // only place for as long as a ping may take.
    link.freeze();

    let result = store.list_keys().await;

    assert!(
        matches!(result, Err(StoreError::Unavailable(Cause::TimedOut))),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_pool_whose_connections_are_all_busy_has_no_connection_free() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let limits = Limits {
        connections: 1,
        connection_wait: Duration::from_secs(2),
        statement: Duration::from_secs(8),
        call: Duration::from_secs(10),
        ..LIMITS
    };
    let store = store_within(db.target().unwrap(), limits).await.unwrap();
    let other = PgPool::connect_with(options).await.unwrap();
    let mut lock = other.begin().await.unwrap();
    sqlx::raw_sql("LOCK TABLE gateway_keys IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let held = store.clone();
    let holding = tokio::spawn(async move { held.list_keys().await });
    let held_up = "SELECT COUNT(*) FROM pg_locks \
                   WHERE NOT granted AND relation = 'gateway_keys'::regclass";
    until(async || db.rows(held_up).await[0][0].int() != Some(0)).await;

    let waited = store.list_accounts(None).await;

    assert!(
        matches!(waited, Err(StoreError::Unavailable(Cause::NoConnection))),
        "{waited:?}"
    );
    lock.rollback().await.unwrap();
    holding.await.unwrap().unwrap();
}
