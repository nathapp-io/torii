//! A report may take far longer than the calls a request makes.

use super::*;
use crate::store::GroupBy;

/// One connection, so that what a report leaves on it is seen.
const ONE: Limits = Limits {
    connections: 1,
    ..SHORT
};

async fn open(db: &TestDb, limits: Limits) -> Store {
    store_within(db.target().unwrap(), limits).await.unwrap()
}

/// The statement limit of the store's connection.
async fn statement_limit(store: &Store) -> String {
    let Backend::Postgres(db) = &*store.backend else {
        panic!("not a PostgreSQL store");
    };
    let shown = db.run(|conn| {
        Box::pin(async move {
            let shown = sqlx::query_scalar("SHOW statement_timeout");
            Ok(shown.fetch_one(conn).await?)
        })
    });
    shown.await.unwrap()
}

#[tokio::test]
async fn a_report_may_take_longer_than_another_call() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    let limits = Limits {
        report: Duration::from_secs(30),
        ..ONE
    };
    let store = open(&db, limits).await;
    let usual = statement_limit(&store).await;
    let held = db.hold_accounts().await;
    let release = async {
        db.until_waiting("accounts", 1).await;
        tokio::time::sleep(limits.call + Duration::from_millis(500)).await;
        held.release().await;
    };

    let report = store.report(GroupBy::Account, UNIX_EPOCH);
    let (report, ()) = tokio::join!(report, release);

    assert!(report.is_ok(), "{report:?}");
    assert_eq!(statement_limit(&store).await, usual);
}

#[tokio::test]
async fn a_report_that_runs_out_of_time_says_so() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    let limits = Limits {
        report: Duration::from_secs(1),
        ..ONE
    };
    let store = open(&db, limits).await;
    let usual = statement_limit(&store).await;
    let held = db.hold_accounts().await;

    let error = store.report(GroupBy::Account, UNIX_EPOCH).await;
    held.release().await;

    let error = error.unwrap_err();
    assert!(matches!(error, StoreError::ReportTimedOut), "{error:?}");
    assert!(!error.is_unavailable());
    assert_eq!(statement_limit(&store).await, usual);
}
