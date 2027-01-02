//! What needs the inside of the backend. The tests that need a server do
//! nothing unless `TORII_TEST_DATABASE_URL` is set.

use std::time::{Duration, Instant, UNIX_EPOCH};

use sqlx::AssertSqlSafe;
use sqlx::postgres::{PgPool, PgSslMode};

mod outage;
mod projects;
mod refusing;
mod report;
mod start;
mod stuck;
mod switch;

use super::pool::{LIMITS, Limits};
use super::*;
use crate::store::queue::{Queued, Sink};
use crate::store::{Backend, Cause, LedgerRow, Scope, Store, StoreError};
use crate::testdb::TestDb;
use crate::usage::Usage;
use crate::wire::Wire;

fn queued(uid: &str) -> Queued {
    Queued {
        uid: uid.to_string(),
        row: LedgerRow {
            at: UNIX_EPOCH,
            key_id: 1,
            project_id: 0,
            tag: None,
            provider: "prov".to_string(),
            account_id: None,
            wire: Wire::Opaque,
            model: None,
            status: 200,
            latency_ms: 1,
            completed: true,
            usage: Usage::default(),
            cost_usd: None,
            billable: false,
            provider_request_id: None,
        },
    }
}

#[tokio::test]
async fn rows_stored_twice_count_once() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    let (first, second) = (db.store().await, db.store().await);

    // As after a failure that came after the commit.
    first.backend.insert_rows(&[queued("a")]).await.unwrap();
    second.backend.insert_rows(&[queued("a")]).await.unwrap();

    let totals = second.totals(&[(Scope::Key(1), UNIX_EPOCH)]).await.unwrap();
    assert_eq!(totals[0].requests, 1);
}

#[tokio::test]
async fn a_row_a_lock_holds_back_counts_before_it_is_stored() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let store = db.store().await;
    let other = PgPool::connect_with(options).await.unwrap();
    let mut lock = other.begin().await.unwrap();
    // Lets the ledger be read and nothing be added to it.
    sqlx::raw_sql("LOCK TABLE ledger IN EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();

    store.record(queued("").row);
    let held = store.totals(&[(Scope::Key(1), UNIX_EPOCH)]).await.unwrap();
    let stored = db.rows("SELECT COUNT(*) FROM ledger").await;
    lock.rollback().await.unwrap();
    assert!(store.flush(Duration::from_secs(10)).await);
    let after = store.totals(&[(Scope::Key(1), UNIX_EPOCH)]).await.unwrap();

    assert_eq!(stored[0][0].int(), Some(0));
    assert_eq!((held[0].requests, after[0].requests), (1, 1));
}

/// What the store makes of a server error of this code.
async fn raised(pool: &PgPool, code: &str) -> StoreError {
    let sql = format!("DO $$ BEGIN RAISE SQLSTATE '{code}'; END $$");
    let result = sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await;
    result.unwrap_err().into()
}

#[tokio::test]
async fn server_codes_say_whether_to_try_again() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let pool = PgPool::connect_with(options).await.unwrap();

    for (code, cause) in [
        ("08006", Cause::Other),
        ("57P01", Cause::ShuttingDown),
        ("57P02", Cause::ShuttingDown),
        ("57P03", Cause::ShuttingDown),
        ("57014", Cause::TimedOut),
        ("25P03", Cause::TimedOut),
        ("53300", Cause::NoConnection),
        ("28P01", Cause::SignInRefused),
        ("28000", Cause::SignInRefused),
    ] {
        let error = raised(&pool, code).await;
        assert!(
            matches!(error, StoreError::Unavailable(found) if found == cause),
            "{code}: {error:?}"
        );
        assert!(error.is_temporary(), "{code}");
    }
    for code in [
        "40001", "40P01", "55P03", "42P01", "P0001", "53100", "25006",
    ] {
        let error = raised(&pool, code).await;
        assert!(
            matches!(error, StoreError::Postgres(_)),
            "{code}: {error:?}"
        );
        assert!(error.is_temporary(), "{code}");
    }
    for code in ["22021", "22003", "23502", "23505", "23514"] {
        let error = raised(&pool, code).await;
        assert!(
            matches!(error, StoreError::Postgres(_)),
            "{code}: {error:?}"
        );
        assert!(!error.is_temporary(), "{code}");
    }
    // Nothing the server says is repeated: it can name a user, a database, a
    // table or a host.
    for code in ["3D000", "42501", "55000", "22023", "XX000"] {
        let sql = format!(
            "DO $$ BEGIN RAISE SQLSTATE '{code}' USING MESSAGE = 'bob at db.internal'; END $$"
        );
        let result = sqlx::raw_sql(AssertSqlSafe(sql)).execute(&pool).await;
        let text = StoreError::from(result.unwrap_err()).to_string();
        assert!(text.ends_with(&format!("(SQLSTATE {code})")), "{text}");
        assert!(
            !text.contains("bob") && !text.contains("internal"),
            "{text}"
        );
    }
}

#[test]
fn client_errors_say_whether_to_try_again_and_show_no_address() {
    use sqlx::Error as Sql;
    use std::io::{Error as Io, ErrorKind};
    let io = |kind, text: &str| Sql::Io(Io::new(kind, text.to_string()));
    let lost = [
        (
            io(ErrorKind::ConnectionRefused, "db.internal"),
            "connection refused",
        ),
        (
            io(
                ErrorKind::Other,
                "failed to lookup address information: db.internal",
            ),
            "name lookup failed",
        ),
        (io(ErrorKind::InvalidData, "db.internal"), "TLS failed"),
        (
            Sql::Tls("certificate is not valid for db.internal".into()),
            "TLS failed",
        ),
        (io(ErrorKind::TimedOut, "db.internal"), "timed out"),
        (Sql::PoolTimedOut, "no connection free"),
        (Sql::Io(Io::other("db.internal")), "other"),
        (Sql::PoolClosed, "other"),
        (Sql::WorkerCrashed, "other"),
    ];
    for (error, cause) in lost {
        let error = StoreError::from(error);
        assert!(matches!(error, StoreError::Unavailable(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            format!("the database cannot be reached: {cause}")
        );
        assert!(std::error::Error::source(&error).is_none());
    }
    assert!(!StoreError::from(Sql::Encode("too large".into())).is_temporary());
    for error in [
        Sql::Configuration("db.internal".into()),
        Sql::Protocol("db.internal".into()),
        Sql::Decode("db.internal".into()),
        Sql::Encode("db.internal".into()),
    ] {
        let text = StoreError::from(error).to_string();
        assert!(!text.contains("internal"), "{text}");
    }
}

/// A store on the test database with other bounds than the usual ones.
async fn store_within(target: PgTarget, limits: Limits) -> Result<Store, StoreError> {
    let db = Postgres::connect_within(target, limits).await?;
    Ok(Store::over(Backend::Postgres(db)))
}

/// Bounds short enough to be waited out, and far enough apart that a test on a
/// busy machine, held up for a second, still meets them in their order.
const SHORT: Limits = Limits {
    connections: 3,
    connection_wait: Duration::from_secs(2),
    ping: Duration::from_secs(2),
    statement: Duration::from_millis(1500),
    call: Duration::from_secs(3),
    ..LIMITS
};

/// The connections of `store`'s pool that are not in use.
fn idle(store: &Store) -> usize {
    let Backend::Postgres(db) = &*store.backend else {
        panic!("not a PostgreSQL store");
    };
    db.idle()
}

/// Waits until `reached` holds, for longer than any bound of a test.
async fn until(mut reached: impl AsyncFnMut() -> bool) {
    let waited = tokio::time::timeout(Duration::from_secs(30), async {
        while !reached().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    waited.await.expect("the state was not reached");
}

#[tokio::test]
async fn the_server_ends_a_statement_before_the_call_is_given_up() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let limits = Limits {
        call: Duration::from_secs(6),
        ..SHORT
    };
    let store = store_within(db.target().unwrap(), limits).await.unwrap();
    let other = PgPool::connect_with(options).await.unwrap();
    let mut lock = other.begin().await.unwrap();
    sqlx::raw_sql("LOCK TABLE gateway_keys IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let started = Instant::now();

    let error = store.list_keys().await.unwrap_err();

    assert!(matches!(error, StoreError::Unavailable(_)), "{error:?}");
    let took = started.elapsed();
    assert!((limits.statement..limits.call).contains(&took), "{took:?}");
}

#[tokio::test]
async fn opening_waits_for_another_process_longer_than_a_statement_may_take() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let other = PgPool::connect_with(options).await.unwrap();
    let mut lock = other.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(schema::SCHEMA_LOCK)
        .execute(&mut *lock)
        .await
        .unwrap();
    let held = SHORT.call + Duration::from_secs(1);
    let release = async {
        let waiting = "SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted";
        until(async || db.rows(waiting).await[0][0].int() != Some(0)).await;
        tokio::time::sleep(held).await;
        lock.rollback().await.unwrap();
    };
    let started = Instant::now();

    let opening = store_within(db.target().unwrap(), SHORT);
    let (opened, ()) = tokio::join!(opening, release);

    assert!(opened.is_ok(), "{:?}", opened.err());
    assert!(started.elapsed() >= held);
}

#[tokio::test]
async fn the_server_ends_a_transaction_that_is_left_idle() {
    let db = TestDb::temporary().await;
    let Some(target) = db.target() else {
        return;
    };
    let limits = Limits {
        idle_in_transaction: Duration::from_millis(200),
        ..LIMITS
    };
    let postgres = Postgres::connect_within(target, limits).await.unwrap();

    let result = postgres
        .run(|conn| {
            Box::pin(async move {
                let mut tx = super::pool::begin(conn).await?;
                tokio::time::sleep(Duration::from_millis(600)).await;
                sqlx::query("SELECT 1").execute(&mut *tx).await?;
                Ok(())
            })
        })
        .await;

    assert!(
        matches!(result, Err(StoreError::Unavailable(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_call_that_panics_is_not_tried_again() {
    let db = TestDb::temporary().await;
    let Some(target) = db.target() else {
        return;
    };
    let postgres = Postgres::connect_within(target, LIMITS).await.unwrap();

    let result: Result<(), StoreError> = postgres
        .run(|_| Box::pin(async { panic!("on purpose") }))
        .await;

    let error = result.unwrap_err();
    assert!(matches!(error, StoreError::Panicked), "{error:?}");
    assert!(!error.is_temporary());
}

/// Each way of not getting a connection is told apart.
#[tokio::test]
async fn a_server_that_cannot_be_used_says_why() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let server = format!("{}:{}", options.get_host(), options.get_port());
    let server = tokio::net::lookup_host(server).await.unwrap().next();
    let link = crate::testlink::Link::start(server.unwrap()).await;
    let cause = async |target: PgTarget| match Postgres::connect_within(target, SHORT).await {
        Err(StoreError::Unavailable(cause)) => cause,
        other => panic!("{:?}", other.err()),
    };

    let wrong = PgTarget(options.clone().password("not-the-password"));
    let encrypted = PgTarget(options.clone().ssl_mode(PgSslMode::Require));
    let unknown = PgTarget(options.clone().host("zz-host.invalid"));
    link.freeze();
    let silent = db.target_through(link.address()).unwrap();

    assert_eq!(cause(wrong).await, Cause::SignInRefused);
    assert_eq!(cause(encrypted).await, Cause::Tls);
    assert_eq!(cause(unknown).await, Cause::NameLookup);
    assert_eq!(cause(silent).await, Cause::TimedOut);
}

/// The look for torii's tables is given up in the time of a call, also when the
/// server's own limit does not end it.
#[tokio::test]
async fn the_look_for_the_tables_does_not_outlast_a_call() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let _store = db.store().await;
    let other = PgPool::connect_with(options).await.unwrap();
    let mut lock = other.begin().await.unwrap();
    sqlx::raw_sql("LOCK TABLE meta IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let limits = Limits {
        statement: Duration::from_secs(120),
        call: Duration::from_millis(500),
        ..LIMITS
    };

    let opening = Postgres::open(db.target().unwrap(), limits, false);
    let opened = tokio::time::timeout(Duration::from_secs(30), opening).await;

    let error = opened.expect("still waiting").err().expect("it opened");
    assert!(
        matches!(error, StoreError::Unavailable(Cause::TimedOut)),
        "{error:?}"
    );
}
