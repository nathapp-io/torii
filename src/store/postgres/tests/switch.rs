//! A server that stops taking writes, as when a standby takes over: no
//! connection to it goes on being read from.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use tokio::sync::Barrier;

use super::super::pool::Retired;
use super::super::why::Why;
use super::*;

const PLACES: usize = 3;
const THREE: Limits = Limits {
    connections: PLACES as u32,
    ..LIMITS
};

fn backend(store: &Store) -> &Postgres {
    let Backend::Postgres(db) = &*store.backend else {
        panic!("not a PostgreSQL store");
    };
    db
}

async fn run_sql(store: &Store, sql: &'static str) -> Result<(), StoreError> {
    backend(store)
        .run(move |conn| {
            Box::pin(async move {
                sqlx::raw_sql(sql).execute(conn).await?;
                Ok(())
            })
        })
        .await
}

/// The server process of each of the pool's connections, all held at once.
async fn sessions(store: &Store) -> HashSet<i32> {
    let together = Arc::new(Barrier::new(PLACES));
    let calls = (0..PLACES).map(|_| {
        let together = together.clone();
        backend(store).run(move |conn| {
            Box::pin(async move {
                let pid = sqlx::query_scalar("SELECT pg_backend_pid()");
                let pid: i32 = pid.fetch_one(conn).await?;
                together.wait().await;
                Ok(pid)
            })
        })
    });
    let pids: HashSet<i32> = join_all(calls)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(pids.len(), PLACES);
    pids
}

#[tokio::test]
async fn once_a_write_is_refused_nothing_is_read_from_an_older_connection() {
    let db = TestDb::temporary().await;
    let Some(role) = db.role().await else {
        return;
    };
    let store = store_within(role.target(), THREE).await.unwrap();
    sessions(&store).await;
    role.set_read_only(true).await;
    run_sql(&store, "SET default_transaction_read_only = on")
        .await
        .unwrap();

    // The other sessions still take writes until the demoted one is met.
    let mut refused = None;
    for n in 0..=PLACES {
        if let Err(error) = store.create_key(&format!("k{n}"), None).await {
            refused = Some(error);
            break;
        }
    }
    let read = store.list_keys().await;
    role.set_read_only(false).await;
    let recovered = store.list_keys().await;
    let written = store.create_key("after", None).await;

    let refused = refused.expect("no write was refused");
    assert!(refused.to_string().contains("25006"), "{refused}");
    assert!(
        matches!(read, Err(StoreError::Unavailable(Cause::NoWrites))),
        "{:?}",
        read.map(|keys| keys.len())
    );
    assert!(recovered.is_ok(), "{:?}", recovered.err());
    assert!(written.is_ok(), "{:?}", written.err());
}

#[tokio::test]
async fn a_new_connection_to_a_read_only_server_is_refused() {
    let db = TestDb::temporary().await;
    let Some(role) = db.role().await else {
        return;
    };
    role.set_read_only(true).await;

    let error = store_within(role.target(), SHORT).await.err().unwrap();

    assert_eq!(
        error.to_string(),
        "the database cannot be reached: the server does not accept writes"
    );
}

#[tokio::test]
async fn a_server_that_refuses_writes_or_shuts_down_retires_every_connection() {
    let db = TestDb::temporary().await;
    let Some(target) = db.target() else {
        return;
    };
    let store = store_within(target, THREE).await.unwrap();

    for code in ["25006", "57P01", "57P02", "57P03"] {
        let before = sessions(&store).await;
        let sql = format!("DO $$ BEGIN RAISE SQLSTATE '{code}'; END $$");
        let raised = backend(&store).run(move |conn| {
            Box::pin(async move {
                sqlx::raw_sql(AssertSqlSafe(sql)).execute(conn).await?;
                Ok(())
            })
        });

        assert!(raised.await.is_err(), "{code}");

        let after = sessions(&store).await;
        assert!(before.is_disjoint(&after), "{code}: {before:?} {after:?}");
    }
}

/// A connection in use at the time is closed when it is given back.
#[tokio::test]
async fn a_connection_in_use_when_the_others_are_retired_is_not_used_again() {
    let db = TestDb::temporary().await;
    let Some(target) = db.target() else {
        return;
    };
    let store = store_within(target, THREE).await.unwrap();
    let before = sessions(&store).await;
    let taken = Arc::new(Barrier::new(2));
    let retired = Arc::new(Barrier::new(2));
    let (took, done) = (taken.clone(), retired.clone());
    let busy = backend(&store).run(move |conn| {
        Box::pin(async move {
            sqlx::raw_sql("SELECT 1").execute(conn).await?;
            took.wait().await;
            done.wait().await;
            Ok(())
        })
    });
    let meanwhile = async {
        taken.wait().await;
        let sql = "DO $$ BEGIN RAISE SQLSTATE '25006'; END $$";
        assert!(run_sql(&store, sql).await.is_err());
        retired.wait().await;
    };

    let (busy, ()) = tokio::join!(busy, meanwhile);
    busy.unwrap();

    let after = sessions(&store).await;
    assert!(before.is_disjoint(&after), "{before:?} {after:?}");
}

/// A connection that the server refuses is as much a sign as a refused write:
/// the ones the pool already has may lead to the same server.
#[tokio::test]
async fn a_refused_new_connection_retires_every_connection() {
    let db = TestDb::temporary().await;
    let Some(role) = db.role().await else {
        return;
    };
    // One connection is open: the one the schema was checked on.
    let store = store_within(role.target(), THREE).await.unwrap();
    let pid = || async {
        backend(&store)
            .run(|conn| {
                Box::pin(async move {
                    let pid = sqlx::query_scalar("SELECT pg_backend_pid()");
                    let pid: i32 = pid.fetch_one(conn).await?;
                    Ok(pid)
                })
            })
            .await
            .unwrap()
    };
    // Each wait lets the connection come back, so that no second one is opened.
    until(async || idle(&store) == 1).await;
    let first = pid().await;
    until(async || idle(&store) == 1).await;
    role.set_read_only(true).await;
    let taken = Arc::new(Barrier::new(2));
    let tried = Arc::new(Barrier::new(2));
    let (took, done) = (taken.clone(), tried.clone());
    let busy = backend(&store).run(move |_| {
        Box::pin(async move {
            took.wait().await;
            done.wait().await;
            Ok(())
        })
    });
    let meanwhile = async {
        taken.wait().await;
        // The only open connection is taken, so this needs a new one.
        let refused = store.list_keys().await;
        tried.wait().await;
        refused.map(|keys| keys.len())
    };
    let bounded = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(busy, meanwhile)
    });

    let (busy, refused) = bounded.await.expect("the calls did not end");
    role.set_read_only(false).await;

    busy.unwrap();
    assert!(
        matches!(refused, Err(StoreError::Unavailable(Cause::NoWrites))),
        "{refused:?}"
    );
    assert_ne!(pid().await, first);
}

#[tokio::test]
async fn an_attempt_that_is_refused_retires_every_connection() {
    let db = TestDb::temporary().await;
    let Some(role) = db.role().await else {
        return;
    };
    role.set_read_only(true).await;
    let PgTarget(options) = role.target();
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(options);
    let retired = Retired::default();
    let why = Why::new(retired.clone());
    let hour = Duration::from_secs(3600);
    assert!(!retired.covers(hour));

    let error = why.ask(&pool, Duration::from_secs(10)).await;

    assert!(
        matches!(error, StoreError::Unavailable(Cause::NoWrites)),
        "{error:?}"
    );
    assert!(retired.covers(hour));
}

#[tokio::test]
async fn a_connection_is_not_kept_longer_than_its_lifetime() {
    assert_eq!(LIMITS.lifetime, Duration::from_secs(300));
    let db = TestDb::temporary().await;
    let Some(target) = db.target() else {
        return;
    };
    let limits = Limits {
        connections: 1,
        lifetime: Duration::from_millis(500),
        ..LIMITS
    };
    let store = store_within(target, limits).await.unwrap();
    let pid = || async {
        backend(&store)
            .run(|conn| {
                Box::pin(async move {
                    let pid = sqlx::query_scalar("SELECT pg_backend_pid()");
                    let pid: i32 = pid.fetch_one(conn).await?;
                    Ok(pid)
                })
            })
            .await
            .unwrap()
    };
    let first = pid().await;

    until(async || pid().await != first).await;
}
