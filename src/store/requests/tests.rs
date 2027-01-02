//! Single requests, on either database.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;
use crate::store::LedgerRow;
use crate::testdb::TestDb;
use crate::usage::Usage;
use crate::wire::Wire;

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn row(key_id: i64, seconds: u64) -> LedgerRow {
    LedgerRow {
        at: at(seconds),
        key_id,
        project_id: 1,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::OpenAiChat,
        model: None,
        status: 200,
        latency_ms: 5,
        completed: true,
        usage: Usage::default(),
        cost_usd: None,
        billable: false,
        provider_request_id: None,
    }
}

const ALL: RequestFilter = RequestFilter {
    of: None,
    failed: false,
    since: UNIX_EPOCH,
    last: 100,
};

/// The latency of each row found, by which a test tells them apart.
async fn found(store: &Store, filter: RequestFilter) -> Vec<u64> {
    let rows = store.requests(filter).await.unwrap();
    rows.iter().map(|row| row.latency_ms).collect()
}

/// Two keys of the default project and one of another.
async fn three_keys(store: &Store) -> [i64; 3] {
    store.create_project("side", None, &[]).await.unwrap();
    let mut ids = [0; 3];
    for (id, (project, label)) in
        ids.iter_mut()
            .zip([("default", "a"), ("default", "b"), ("side", "c")])
    {
        let made = store.create_key_in(project, label, None, &[]).await;
        *id = made.unwrap().0.id;
    }
    ids
}

#[tokio::test]
async fn the_newest_request_comes_first_and_shows_all_that_is_stored() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let [key, ..] = three_keys(&store).await;
    let account = store.add_account("prov", "one", b"secret").await.unwrap();
    store.record(row(key, 10));
    store.record_as(
        "named".to_string(),
        LedgerRow {
            tag: Some("t".to_string()),
            account_id: Some(account.id),
            model: Some("m".to_string()),
            status: 201,
            latency_ms: 77,
            completed: false,
            usage: Usage {
                input: Some(3),
                cache_read: Some(4),
                ..Usage::default()
            },
            cost_usd: Some(0.25),
            provider_request_id: Some("up-1".to_string()),
            ..row(key, 20)
        },
    );

    let rows = store.requests(ALL).await.unwrap();

    let newest = RequestRow {
        id: Some("named".to_string()),
        provider_request_id: Some("up-1".to_string()),
        at: at(20),
        key: "a".to_string(),
        project: "default".to_string(),
        provider: "prov".to_string(),
        account: Some("one".to_string()),
        model: Some("m".to_string()),
        tag: Some("t".to_string()),
        status: 201,
        latency_ms: 77,
        completed: false,
        tokens: Some(7),
        cost_usd: Some(0.25),
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], newest);
    assert_eq!(rows[1].at, at(10));
    let named = store.request("named".to_string()).await.unwrap();
    assert_eq!(named, Some(newest));
    assert_eq!(store.request("other".to_string()).await.unwrap(), None);
}

#[tokio::test]
async fn unknown_tokens_and_cost_are_none_and_not_zero() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let zero = Usage {
        output: Some(0),
        ..Usage::default()
    };
    store.record(LedgerRow {
        usage: zero,
        cost_usd: Some(0.0),
        ..row(1, 20)
    });
    store.record(row(1, 10));

    let rows = store.requests(ALL).await.unwrap();

    let used: Vec<_> = rows.iter().map(|row| (row.tokens, row.cost_usd)).collect();
    assert_eq!(used, [(Some(0), Some(0.0)), (None, None)]);
    assert_eq!(rows[0].account, None);
}

/// Four counts of the largest size are more than the database can add up.
#[tokio::test]
async fn huge_counts_do_not_fail_the_list() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let usage = Usage {
        input: Some(u64::MAX),
        output: Some(u64::MAX),
        cache_read: Some(u64::MAX),
        ..Usage::default()
    };
    store.record(LedgerRow { usage, ..row(1, 1) });

    let rows = store.requests(ALL).await.unwrap();

    assert_eq!(rows[0].tokens, Some(u64::MAX));
}

#[tokio::test]
async fn two_requests_of_one_moment_keep_their_order() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for latency_ms in 1..=5 {
        store.record(LedgerRow {
            latency_ms,
            ..row(1, 10)
        });
    }

    assert_eq!(found(&store, ALL).await, [5, 4, 3, 2, 1]);
}

#[tokio::test]
async fn only_the_asked_key_project_or_account_is_listed() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let [a, b, c] = three_keys(&store).await;
    let account = store.add_account("prov", "one", b"secret").await.unwrap();
    for (latency_ms, key, account_id) in [
        (1, a, None),
        (2, b, Some(account.id)),
        (3, c, Some(account.id)),
    ] {
        store.record(LedgerRow {
            latency_ms,
            account_id,
            ..row(key, latency_ms)
        });
    }
    let project = store.create_project("empty", None, &[]).await.unwrap().id;
    let side = project - 1;

    for (of, expected) in [
        (RequestOf::Key(a), vec![1]),
        (RequestOf::Project(1), vec![2, 1]),
        (RequestOf::Project(side), vec![3]),
        (RequestOf::Project(project), vec![]),
        (RequestOf::Account(account.id), vec![3, 2]),
    ] {
        let filter = RequestFilter {
            of: Some(of),
            ..ALL
        };
        assert_eq!(found(&store, filter).await, expected, "{of:?}");
    }
}

#[tokio::test]
async fn failed_takes_errors_and_replies_that_did_not_end() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for (latency_ms, status, completed) in [
        (1, 200, true),
        (2, 200, false),
        (3, 399, true),
        (4, 400, true),
        (5, 499, false),
        (6, 503, false),
    ] {
        store.record(LedgerRow {
            latency_ms,
            status,
            completed,
            ..row(1, latency_ms)
        });
    }

    let failed = RequestFilter {
        failed: true,
        ..ALL
    };
    assert_eq!(found(&store, failed).await, [6, 5, 4, 2]);
    let of_one = RequestFilter {
        of: Some(RequestOf::Key(2)),
        ..failed
    };
    assert!(found(&store, of_one).await.is_empty());
}

#[tokio::test]
async fn no_more_than_last_rows_come_back_and_none_from_before() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for seconds in 1..=5 {
        store.record(LedgerRow {
            latency_ms: seconds,
            ..row(1, seconds)
        });
    }

    let two = RequestFilter { last: 2, ..ALL };
    assert_eq!(found(&store, two).await, [5, 4]);
    let since = RequestFilter {
        since: at(3),
        ..ALL
    };
    assert_eq!(found(&store, since).await, [5, 4, 3]);
}

#[tokio::test]
async fn a_deleted_key_and_account_are_named_as_deleted() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let [_, _, key] = three_keys(&store).await;
    let account = store.add_account("prov", "one", b"secret").await.unwrap();
    store.record(LedgerRow {
        account_id: Some(account.id),
        ..row(key, 10)
    });
    // A key that the database does not hold at all.
    store.record(row(999, 5));
    store.delete_account(account.id).await.unwrap();
    store.delete_key(key).await.unwrap();

    let rows = store.requests(ALL).await.unwrap();

    assert_eq!(rows[0].key, format!("c#{key} (deleted)"));
    assert_eq!(rows[0].account.as_deref(), Some("one#1 (deleted)"));
    assert_eq!(rows[0].project, "side");
    assert_eq!(
        (rows[1].key.as_str(), rows[1].project.as_str()),
        ("#999", "-")
    );
}
