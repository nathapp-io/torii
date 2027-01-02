//! Two reports run at once, on either database.

use std::sync::mpsc;

use super::*;
use crate::store::{KeyChange, LedgerRow, Totals};
use crate::testdb::TestDb;
use crate::usage::Usage;
use crate::wire::Wire;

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

/// An answered request of the key, one second after 1970, with no counts and
/// no cost.
fn row(key_id: i64) -> LedgerRow {
    LedgerRow {
        at: UNIX_EPOCH + Duration::from_secs(1),
        key_id,
        project_id: 0,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::AnthropicMessages,
        model: Some("m".to_string()),
        status: 200,
        latency_ms: 5,
        completed: true,
        usage: Usage::default(),
        cost_usd: None,
        billable: false,
        provider_request_id: None,
    }
}

/// A row with one token count, and the cost if it had a price.
fn used(key_id: i64, cost_usd: Option<f64>) -> LedgerRow {
    let usage = Usage {
        output: Some(10),
        ..Usage::default()
    };
    LedgerRow {
        usage,
        cost_usd,
        ..row(key_id)
    }
}

/// Three requests of no price, each with one count that `used` does not set.
fn only_one_count(key_id: i64) -> [LedgerRow; 3] {
    let usages = [
        Usage {
            input: Some(1),
            ..Usage::default()
        },
        Usage {
            cache_read: Some(1),
            ..Usage::default()
        },
        Usage {
            cache_write: Some(1),
            ..Usage::default()
        },
    ];
    usages.map(|usage| LedgerRow {
        usage,
        ..row(key_id)
    })
}

/// The id of a new key in the project.
async fn key_in(store: &Store, project: &str, label: &str) -> i64 {
    let made = store.create_key_in(project, label, None, &[]).await;
    made.unwrap().0.id
}

#[tokio::test]
async fn account_report_names_deleted_account() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let account = store.add_account("prov", "one", b"secret").await.unwrap();
    let key = key_in(&store, "default", "key").await;
    store.record(LedgerRow {
        account_id: Some(account.id),
        ..used(key, Some(0.5))
    });
    store.delete_account(account.id).await.unwrap();

    let rows = store.report(GroupBy::Account, UNIX_EPOCH).await.unwrap();

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].group, "prov/one#1 (deleted)");
}

#[tokio::test]
async fn account_report_keeps_deleted_and_reused_names_separate() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let deleted = store.add_account("prov", "one", b"secret").await.unwrap();
    let key = key_in(&store, "default", "key").await;
    store.record(LedgerRow {
        account_id: Some(deleted.id),
        ..used(key, Some(0.5))
    });
    store.delete_account(deleted.id).await.unwrap();
    let current = store.add_account("prov", "one", b"new").await.unwrap();
    store.record(LedgerRow {
        account_id: Some(current.id),
        ..used(key, Some(0.5))
    });

    let rows = store.report(GroupBy::Account, UNIX_EPOCH).await.unwrap();

    assert_eq!(
        rows.iter()
            .map(|row| row.group.as_str())
            .collect::<Vec<_>>(),
        ["prov/one", "prov/one#1 (deleted)"]
    );
    assert!(rows.iter().all(|row| row.totals.requests == 1));
}

#[tokio::test]
async fn reports_count_priced_and_unpriced() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    // `use_by_key` counts the rows of keys there are.
    let key = key_in(&store, "default", "a").await;

    for one in [used(key, Some(0.5)), used(key, None), row(key)] {
        store.record(one);
    }
    // Any one of the four counts makes a request a counted one.
    for one in only_one_count(key) {
        store.record(one);
    }

    for by in [GroupBy::Key, GroupBy::Model, GroupBy::Project] {
        let rows = store.report(by, UNIX_EPOCH).await.unwrap();
        let [one] = &rows[..] else {
            panic!("{by:?}: {rows:?}");
        };
        let counts = (one.totals.requests, one.counted, one.unpriced);
        assert_eq!(counts, (6, 5, 4), "{by:?}");
    }
    let used = store.use_by_key(UNIX_EPOCH).await.unwrap();
    assert_eq!((used[0].counted, used[0].unpriced), (5, 4));
}

#[tokio::test]
async fn use_by_key_tells_same_labels_apart() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let app = store.create_project("app", None, &[]).await.unwrap().id;
    let gone = key_in(&store, "default", "ci").await;
    store.delete_key(gone).await.unwrap();
    let new = key_in(&store, "app", "ci").await;
    let early = LedgerRow {
        at: UNIX_EPOCH,
        ..used(new, Some(4.0))
    };
    let unknown = LedgerRow {
        billable: true,
        ..row(new)
    };
    for one in [used(gone, Some(0.5)), used(new, None), unknown, early] {
        store.record(one);
    }

    let since = UNIX_EPOCH + Duration::from_secs(1);
    let got = store.use_by_key(since).await.unwrap();

    let totals = |requests, cost_usd| Totals {
        requests,
        tokens: 10,
        cost_usd,
    };
    let [first, second] = &got[..] else {
        panic!("{got:?}");
    };
    assert_eq!((first.key_id, second.key_id), (gone, new));
    assert_ne!(first.project_id, app);
    assert_eq!(second.project_id, app);
    assert_eq!(first.totals, totals(1, 0.5));
    assert_eq!(second.totals, totals(2, 0.0));
    assert_eq!((first.counted, first.unpriced), (1, 0));
    assert_eq!((second.counted, second.unpriced), (1, 1));
}

#[tokio::test]
async fn models_of_a_project_leave_others_out() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let app = store.create_project("app", None, &[]).await.unwrap().id;
    let stays = key_in(&store, "app", "a").await;
    let deleted = key_in(&store, "app", "b").await;
    let moves = key_in(&store, "default", "c").await;
    let other = key_in(&store, "default", "d").await;
    for one in [
        used(stays, Some(0.5)),
        used(deleted, None),
        used(moves, Some(0.25)),
        used(other, Some(8.0)),
    ] {
        store.record(one);
    }
    store.delete_key(deleted).await.unwrap();
    let change = KeyChange {
        project: Some("app".to_string()),
        ..KeyChange::default()
    };
    store.edit_key(moves, change).await.unwrap();

    let rows = store
        .history(GroupBy::Model, UNIX_EPOCH, Step::Day, Some(app))
        .await
        .unwrap();

    let [one] = &rows[..] else {
        panic!("{rows:?}");
    };
    let one = &one.row;
    assert_eq!(one.group, "m");
    assert_eq!((one.totals.requests, one.counted, one.unpriced), (3, 3, 1));
    assert_eq!(one.totals.cost_usd, 0.75);
}

#[tokio::test]
async fn every_report_waits_for_a_turn() {
    let db = TestDb::temporary().await;
    let mut store = db.store().await;
    store.report_wait = Duration::from_millis(10);
    let _held = store.reports.clone().acquire_many_owned(2).await.unwrap();

    let by_key = store.use_by_key(UNIX_EPOCH).await;
    let models = store
        .history(GroupBy::Model, UNIX_EPOCH, Step::Day, None)
        .await;

    assert!(matches!(by_key, Err(StoreError::ReportsBusy)));
    assert!(matches!(models, Err(StoreError::ReportsBusy)));
}

#[tokio::test]
async fn a_history_is_split_at_whole_hours_and_days() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let key = key_in(&store, "default", "a").await;
    let day = Duration::from_secs(86_400);
    let hour = Duration::from_secs(3600);
    let second = Duration::from_secs(1);
    let midnight = UNIX_EPOCH + 100 * day;
    for at in [
        midnight - second,
        midnight,
        midnight + hour - second,
        midnight + hour,
        midnight + day - second,
        midnight + day,
    ] {
        store.record(LedgerRow {
            at,
            ..used(key, Some(0.5))
        });
    }

    for (step, expected) in [
        (Step::Day, vec![(midnight, 4), (midnight + day, 1)]),
        (
            Step::Hour,
            vec![
                (midnight, 2),
                (midnight + hour, 1),
                (midnight + 23 * hour, 1),
                (midnight + day, 1),
            ],
        ),
    ] {
        let rows = store.history(GroupBy::Key, midnight, step, None).await;
        let rows = rows.unwrap();
        let split: Vec<_> = rows
            .iter()
            .map(|one| (one.start, one.row.totals.requests))
            .collect();
        assert_eq!(split, expected, "{step:?}");
        assert!(rows.iter().all(|one| one.row.group == "a"));
    }
}

#[tokio::test]
async fn a_history_has_every_grouping_of_a_report() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for _ in 0..2 {
        // The second may have the label of the first, which is deleted.
        let key = key_in(&store, "default", "a").await;
        store.record(used(key, None));
        store.delete_key(key).await.unwrap();
    }

    for by in [
        GroupBy::Key,
        GroupBy::Project,
        GroupBy::Provider,
        GroupBy::Account,
        GroupBy::Model,
        GroupBy::Tag,
    ] {
        let split = store.history(by, UNIX_EPOCH, Step::Day, None).await;
        let split: Vec<ReportRow> = split.unwrap().into_iter().map(|one| one.row).collect();
        let whole = store.report(by, UNIX_EPOCH).await.unwrap();
        assert_eq!(split, whole, "{by:?}");
        let groups = if by == GroupBy::Key { 2 } else { 1 };
        assert_eq!(split.len(), groups, "{by:?}");
    }
}

/// Callers choose tags and providers name models, so there may be any number.
#[tokio::test]
async fn a_history_sums_up_all_but_the_most_used_tags_and_models() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let key = key_in(&store, "default", "a").await;
    let day = Duration::from_secs(86_400);
    for n in 0..MOST_GROUPS + 3 {
        // The last three are used once, and one of them on another day.
        for at in 0..if n < MOST_GROUPS { 2 } else { 1 } {
            let name = (n > 0).then(|| format!("n{n:04}"));
            store.record(LedgerRow {
                at: UNIX_EPOCH + day * u32::from(at == 1 || n == MOST_GROUPS),
                tag: name.clone(),
                model: name,
                ..used(key, Some(0.5))
            });
        }
    }
    assert!(store.flush(Duration::from_secs(30)).await);

    for by in [GroupBy::Tag, GroupBy::Model] {
        let rows = store
            .history(by, UNIX_EPOCH, Step::Day, None)
            .await
            .unwrap();

        let (rest, own): (Vec<_>, Vec<_>) = rows.iter().partition(|one| one.row.group.is_empty());
        let rest: Vec<_> = rest
            .iter()
            .map(|one| (one.start, one.row.totals.requests, one.row.totals.cost_usd))
            .collect();
        assert_eq!(rest, [(UNIX_EPOCH, 2, 1.0), (UNIX_EPOCH + day, 1, 0.5)]);
        assert_eq!(own.len(), 2 * MOST_GROUPS as usize);
        // Having none counts as one of them.
        assert_eq!(own[0].row.group, "-");
        // The whole list is there for the command.
        let all = store.report(by, UNIX_EPOCH).await.unwrap();
        assert_eq!(all.len(), MOST_GROUPS as usize + 3);
    }
}

mod narrowed;
