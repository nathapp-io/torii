use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;
use crate::config::Tier;
use crate::store::queue::{Queued, Sink};
use crate::store::sqlite::TOTALS;
use crate::testdb::TestDb;
use rusqlite::{Connection, TransactionBehavior};

mod project;
mod prune;

/// Long enough for every row to be stored.
const SOON: Duration = Duration::from_secs(10);

async fn stored(store: &Store) {
    assert!(store.flush(SOON).await);
}

/// The total from one start time.
async fn total(store: &Store, key_id: i64, since: SystemTime) -> Totals {
    let of = [(Scope::Key(key_id), since)];
    let mut totals = store.totals(&of).await.unwrap();
    totals.remove(0)
}

const PRICE: Price = Price {
    input: 1.0,
    output: 4.0,
    cache_read: 0.1,
    cache_write: 1.25,
    tiers: Vec::new(),
};

fn tokens(input: u64, output: u64, read: u64, write: u64) -> Usage {
    Usage {
        model: None,
        input: Some(input),
        output: Some(output),
        cache_read: Some(read),
        cache_write: Some(write),
        billed: None,
    }
}

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn row(key_id: i64, seconds: u64) -> LedgerRow {
    LedgerRow {
        at: at(seconds),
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

#[test]
fn cost_uses_per_million_prices() {
    let usage = tokens(1_000_000, 500_000, 2_000_000, 0);

    let got = cost(&usage, Some(&PRICE)).unwrap();

    assert!((got - 3.2).abs() < 1e-12, "{got}");
}

#[test]
fn cost_is_none_without_price_or_without_usage() {
    assert_eq!(cost(&tokens(1, 1, 1, 1), None), None);
    assert_eq!(cost(&Usage::default(), Some(&PRICE)), None);
    let partial = Usage {
        output: Some(1_000_000),
        ..Usage::default()
    };
    assert_eq!(cost(&partial, Some(&PRICE)), Some(4.0));
}

/// Cached tokens are part of the prompt, and the tier prices all of it.
#[test]
fn a_long_prompt_is_priced_at_the_highest_tier_it_is_above() {
    let tier = |above_tokens, rate| Tier {
        above_tokens,
        input: rate,
        output: rate,
        cache_read: Some(rate),
        cache_write: Some(rate),
    };
    // The order in the config does not matter.
    let price = Price {
        tiers: vec![tier(2_000, 20.0), tier(1_000, 10.0)],
        ..PRICE
    };
    let cases = [
        ((1_000, 0, 0), 1_000.0),
        ((1_001, 0, 0), 10_010.0),
        ((1, 500, 500), 10_010.0),
        ((2_000, 0, 0), 20_000.0),
        ((2_001, 0, 0), 40_020.0),
    ];
    for ((input, read, write), millionths) in cases {
        let got = cost(&tokens(input, 0, read, write), Some(&price)).unwrap();
        assert!(
            (got - millionths / 1e6).abs() < 1e-12,
            "{input} {read} {write}: {got}"
        );
    }
    // The size of the reply is not that of the prompt, but its price follows.
    let got = cost(&tokens(1_000, 5_000, 0, 0), Some(&price)).unwrap();
    assert!((got - 0.021).abs() < 1e-12, "{got}");
    let got = cost(&tokens(1_001, 5_000, 0, 0), Some(&price)).unwrap();
    assert!((got - 0.060_01).abs() < 1e-12, "{got}");
}

#[test]
fn a_billed_cost_goes_before_the_price() {
    let billed = Usage {
        billed: Some(0.5),
        ..tokens(1_000_000, 1_000_000, 0, 0)
    };
    assert_eq!(cost(&billed, Some(&PRICE)), Some(0.5));
    assert_eq!(cost(&billed, None), Some(0.5));
}

#[tokio::test]
async fn totals_and_unknown_count() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    assert_eq!(total(&store, 1, at(0)).await, Totals::default());
    let known = LedgerRow {
        usage: tokens(1, 2, 3, 4),
        cost_usd: Some(0.5),
        ..row(1, 100)
    };
    let partly = LedgerRow {
        usage: Usage {
            input: Some(100),
            ..Usage::default()
        },
        cost_usd: Some(0.25),
        ..row(1, 101)
    };
    // Speech, say: torii reads no usage of it, but it is billed.
    let opaque = LedgerRow {
        wire: Wire::Opaque,
        billable: true,
        ..row(1, 102)
    };
    let billed = LedgerRow {
        billable: true,
        ..row(1, 103)
    };
    // No counts, but nothing that costs either, such as counting tokens.
    let free = row(1, 103);
    let failed = [199, 300, 429, 499, 500].map(|status| LedgerRow {
        status,
        ..row(1, 103)
    });
    let left = LedgerRow {
        status: 499,
        ..billed.clone()
    };
    for one in [known, partly, opaque, left, billed, free, row(2, 104)]
        .iter()
        .chain(&failed)
    {
        store.record(one.clone());
    }

    // The same from the queue as from the database.
    let queued = total(&store, 1, at(0)).await;
    stored(&store).await;
    let got = total(&store, 1, at(0)).await;
    assert_eq!(queued, got);

    let expected = Totals {
        requests: 11,
        tokens: 110,
        cost_usd: 0.75,
        unknown_usage: 3,
    };
    assert_eq!(got, expected);
}

/// A row from before there was a mark does not say whether it was billed.
#[tokio::test]
async fn a_row_without_a_mark_is_judged_by_its_reply() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let opaque = LedgerRow {
        wire: Wire::Opaque,
        ..row(1, 101)
    };
    let failed = LedgerRow {
        status: 500,
        ..row(1, 102)
    };
    for one in [row(1, 100), opaque, failed] {
        store.record(one);
    }
    stored(&store).await;
    let sql = "UPDATE ledger SET billable = NULL";
    db.execute(sql, sql).await;

    assert_eq!(total(&store, 1, at(0)).await.unknown_usage, 1);
}

#[tokio::test]
async fn totals_are_given_for_each_start_in_order() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for seconds in [100, 200, 300] {
        store.record(row(1, seconds));
    }

    let starts = [250, 0, 150].map(|seconds| (Scope::Key(1), at(seconds)));
    let queued = store.totals(&starts).await.unwrap();
    stored(&store).await;
    let totals = store.totals(&starts).await.unwrap();
    assert_eq!(queued, totals);

    let requests: Vec<u64> = totals.iter().map(|t| t.requests).collect();
    assert_eq!(requests, [1, 3, 2]);
    assert!(store.totals(&[]).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_count_too_large_for_the_database_does_not_break_the_totals() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let huge = LedgerRow {
        usage: tokens(u64::MAX, u64::MAX, 0, 0),
        ..row(1, 100)
    };
    store.record(huge.clone());
    store.record(huge);

    let queued = total(&store, 1, at(0)).await;
    stored(&store).await;
    let got = total(&store, 1, at(0)).await;
    assert_eq!(queued, got);

    assert_eq!(got.tokens, u64::MAX);
}

#[tokio::test]
async fn report_groups_by_each_dimension_and_respects_since() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let (alice, _) = store.create_key("alice", None).await.unwrap();
    let (bob, _) = store.create_key("bob", None).await.unwrap();
    let account = store.add_account("prov", "one", b"sealed").await.unwrap();
    let full = |key: i64, seconds| LedgerRow {
        account_id: Some(account.id),
        model: Some("m".to_string()),
        tag: Some("t".to_string()),
        usage: tokens(1, 0, 0, 0),
        ..row(key, seconds)
    };
    let other = LedgerRow {
        provider: "other".to_string(),
        ..row(bob.id, 200)
    };
    let gone = LedgerRow {
        account_id: Some(99),
        ..row(bob.id, 200)
    };
    // Before `since`, so in no group.
    for one in [full(alice.id, 99), full(alice.id, 100), other, gone] {
        store.record(one);
    }

    let groups = async |by| -> Vec<(String, u64)> {
        let rows = store.report(by, at(100)).await.unwrap();
        rows.into_iter()
            .map(|row| (row.group, row.totals.requests))
            .collect()
    };

    let pairs = |list: &[(&str, u64)]| -> Vec<(String, u64)> {
        list.iter().map(|(g, n)| (g.to_string(), *n)).collect()
    };
    assert_eq!(
        groups(GroupBy::Key).await,
        pairs(&[("alice", 1), ("bob", 2)])
    );
    assert_eq!(
        groups(GroupBy::Provider).await,
        pairs(&[("other", 1), ("prov", 2)])
    );
    assert_eq!(
        groups(GroupBy::Account).await,
        pairs(&[("#99", 1), ("-", 1), ("prov/one", 1)])
    );
    assert_eq!(groups(GroupBy::Model).await, pairs(&[("-", 2), ("m", 1)]));
    assert_eq!(groups(GroupBy::Tag).await, pairs(&[("-", 2), ("t", 1)]));
}

#[tokio::test]
async fn sqlite_totals_for_a_key_use_the_key_and_time_index() {
    let store = Store::open_in_memory().await.unwrap();
    let conn = store.conn().unwrap();
    let sql = format!(
        "EXPLAIN QUERY PLAN SELECT {TOTALS} FROM ledger l WHERE l.key_id = 1 AND l.at >= 0"
    );

    let plan: String = conn.query_row(&sql, [], |row| row.get(3)).unwrap();

    assert!(plan.contains("USING INDEX ledger_by_key"), "{plan}");
}

/// The rows of the ledger, read past the queue.
fn count(conn: &Connection) -> i64 {
    conn.query_row("SELECT COUNT(*) FROM ledger", [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn a_row_that_a_sqlite_lock_holds_back_counts_before_it_is_stored() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    let store = Store::open(&path).await.unwrap();
    let mut other = Connection::open(&path).unwrap();
    let lock = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let started = std::time::Instant::now();

    store.record(row(1, 100));
    // Time for the writer to meet the lock.
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(total(&store, 1, at(0)).await.requests, 1);
    assert_eq!(count(&lock), 0);
    // A writer that waited for the lock would have held up that read.
    assert!(started.elapsed() < Duration::from_secs(2));
    // Other calls still wait for a lock as before, though the insert failed.
    assert_eq!(busy_wait(&store), 5_000);
    lock.rollback().unwrap();
    stored(&store).await;
    assert_eq!(total(&store, 1, at(0)).await.requests, 1);
    assert_eq!(count(&other), 1);
    assert_eq!(busy_wait(&store), 5_000);
}

fn busy_wait(store: &Store) -> i64 {
    let conn = store.conn().unwrap();
    conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn a_read_only_sqlite_database_keeps_the_rows_until_it_can_be_written() {
    let store = Store::open_in_memory().await.unwrap();
    let set = |sql| store.conn().unwrap().execute_batch(sql).unwrap();
    set("PRAGMA query_only = ON");

    store.record(row(1, 100));

    assert!(!store.flush(Duration::from_millis(500)).await);
    assert_eq!(count(&store.conn().unwrap()), 0);
    assert_eq!(total(&store, 1, at(0)).await.requests, 1);
    set("PRAGMA query_only = OFF");
    stored(&store).await;
    assert_eq!(count(&store.conn().unwrap()), 1);
}

#[tokio::test]
async fn a_row_stored_under_a_sqlite_lock_and_not_yet_confirmed_counts_once() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("gateway.db");
    let store = Store::open(&path).await.unwrap();
    let mut other = Connection::open(&path).unwrap();
    let lock = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    store.record(row(1, 100));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let uid = store.queue.waiting_for(&[Scope::Key(1)])[0].0.clone();

    // The row reaches the database while it is still in the queue: nothing
    // awaits between the commit and the copy of the queue.
    lock.execute(
        "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed, uid)
         VALUES (100000, 1, 'prov', 'anthropic-messages', 200, 5, 1, ?1)",
        [uid],
    )
    .unwrap();
    lock.commit().unwrap();

    assert_eq!(total(&store, 1, at(0)).await.requests, 1);
    stored(&store).await;
    assert_eq!(total(&store, 1, at(0)).await.requests, 1);
    assert_eq!(count(&other), 1);
}

#[tokio::test]
async fn a_report_waits_for_the_rows_just_recorded() {
    let db = TestDb::temporary().await;
    let store = db.store().await;

    store.record(row(1, 100));
    let rows = store.report(GroupBy::Key, at(0)).await.unwrap();

    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn a_row_left_out_by_uid_leaves_the_others_counted() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let queued = |uid: &str| Queued {
        uid: uid.to_string(),
        row: row(1, 100),
    };
    let rows = [queued("a"), queued("b")];
    // Twice, as after a failure that came after the commit.
    store.backend.insert_rows(&rows).await.unwrap();
    store.backend.insert_rows(&rows).await.unwrap();
    // A row from before there were uids, which only SQLite holds.
    let older = u64::from(!db.is_postgres());
    if !db.is_postgres() {
        let insert =
            "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed)
             VALUES (100000, 1, 'prov', 'opaque', 200, 1, 1)";
        db.execute(insert, insert).await;
    }

    let except = vec!["a".to_string()];
    let totals = match &*store.backend {
        Backend::Sqlite(backend) => backend.totals(vec![(Scope::Key(1), 0)], except).await,
        Backend::Postgres(backend) => backend.totals(vec![(Scope::Key(1), 0)], except).await,
    };

    assert_eq!(totals.unwrap()[0].requests, 1 + older);
    assert_eq!(total(&store, 1, at(0)).await.requests, 2 + older);
}
