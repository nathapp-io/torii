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

#[tokio::test]
async fn a_third_report_waits_for_its_turn_without_a_connection() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    let limits = Limits {
        connections: 3,
        report: Duration::from_secs(30),
        ..SHORT
    };
    let store = open(&db, limits).await;
    let mut hurried = store.clone();
    hurried.report_wait = Duration::from_millis(100);
    let mut held = db.hold_writes("ledger").await;
    held.execute("LOCK TABLE ledger IN ACCESS EXCLUSIVE MODE")
        .await;
    let running = [(); 2].map(|()| {
        let store = store.clone();
        tokio::spawn(async move { store.report(GroupBy::Key, UNIX_EPOCH).await })
    });
    db.until_waiting("ledger", 2).await;

    let mut third = std::pin::pin!(store.report(GroupBy::Key, UNIX_EPOCH));
    tokio::select! {
        biased;
        done = &mut third => panic!("it did not wait: {done:?}"),
        () = std::future::ready(()) => {}
    }
    // The one connection left is free for another call.
    assert!(store.find_key("torii_none").await.unwrap().is_none());
    // A caller who leaves does not give up the turn of work that goes on.
    for report in running {
        report.abort();
        assert!(report.await.unwrap_err().is_cancelled());
    }
    let refused = hurried.report(GroupBy::Key, UNIX_EPOCH).await;
    held.release().await;

    assert!(
        matches!(refused, Err(StoreError::ReportsBusy)),
        "{refused:?}"
    );
    third.await.unwrap();
    hurried.report(GroupBy::Key, UNIX_EPOCH).await.unwrap();
}

/// A column outside the index would make each limit check read the table too.
#[test]
fn the_index_of_a_key_holds_every_column_that_a_limit_check_reads() {
    let (_, index) = MIGRATIONS[0].split_once("INDEX ledger_by_key").unwrap();
    let (index, _) = index.split_once(';').unwrap();
    let held: Vec<&str> = index
        .split(|c: char| !c.is_ascii_lowercase() && c != '_')
        .collect();
    let mut read = 0;

    for rest in super::super::ledger::TOTALS.split("l.").skip(1) {
        let column = rest
            .split(|c: char| !c.is_ascii_lowercase() && c != '_')
            .next()
            .unwrap();
        assert!(held.contains(&column), "{column} is not in the index");
        read += 1;
    }

    assert_eq!(read, 5);
}
