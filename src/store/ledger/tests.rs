use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;

const PRICE: Price = Price {
    input: 1.0,
    output: 4.0,
    cache_read: 0.1,
    cache_write: 1.25,
};

fn tokens(input: u64, output: u64, read: u64, write: u64) -> Usage {
    Usage {
        model: None,
        input: Some(input),
        output: Some(output),
        cache_read: Some(read),
        cache_write: Some(write),
    }
}

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn row(key_id: i64, seconds: u64) -> LedgerRow {
    LedgerRow {
        at: at(seconds),
        key_id,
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

#[test]
fn totals_and_unknown_count() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.totals_for_key(1, at(0)).unwrap(), Totals::default());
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
    let opaque = LedgerRow {
        wire: Wire::Opaque,
        ..row(1, 102)
    };
    // No counts, but no successful reply either.
    let failed = [199, 300, 429, 499, 500].map(|status| LedgerRow {
        status,
        ..row(1, 103)
    });
    let no_content = LedgerRow {
        status: 204,
        ..row(1, 103)
    };
    for one in [known, partly, opaque, no_content, row(1, 103), row(2, 104)]
        .iter()
        .chain(&failed)
    {
        store.record(one).unwrap();
    }

    let got = store.totals_for_key(1, at(0)).unwrap();

    let expected = Totals {
        requests: 10,
        tokens: 110,
        cost_usd: 0.75,
        unknown_usage: 2,
    };
    assert_eq!(got, expected);
}

#[test]
fn a_count_too_large_for_the_database_does_not_break_the_totals() {
    let store = Store::open_in_memory().unwrap();
    let huge = LedgerRow {
        usage: tokens(u64::MAX, u64::MAX, 0, 0),
        ..row(1, 100)
    };
    store.record(&huge).unwrap();
    store.record(&huge).unwrap();

    let got = store.totals_for_key(1, at(0)).unwrap();

    assert_eq!(got.tokens, u64::MAX);
}

#[test]
fn report_groups_by_each_dimension_and_respects_since() {
    let store = Store::open_in_memory().unwrap();
    let (alice, _) = store.create_key("alice", None).unwrap();
    let (bob, _) = store.create_key("bob", None).unwrap();
    let account = store.add_account("prov", "one", b"sealed").unwrap();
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
        store.record(&one).unwrap();
    }

    let groups = |by| -> Vec<(String, u64)> {
        let rows = store.report(by, at(100)).unwrap();
        rows.into_iter()
            .map(|row| (row.group, row.totals.requests))
            .collect()
    };

    let pairs = |list: &[(&str, u64)]| -> Vec<(String, u64)> {
        list.iter().map(|(g, n)| (g.to_string(), *n)).collect()
    };
    assert_eq!(groups(GroupBy::Key), pairs(&[("alice", 1), ("bob", 2)]));
    assert_eq!(
        groups(GroupBy::Provider),
        pairs(&[("other", 1), ("prov", 2)])
    );
    assert_eq!(
        groups(GroupBy::Account),
        pairs(&[("#99", 1), ("-", 1), ("prov/one", 1)])
    );
    assert_eq!(groups(GroupBy::Model), pairs(&[("-", 2), ("m", 1)]));
    assert_eq!(groups(GroupBy::Tag), pairs(&[("-", 2), ("t", 1)]));
}

#[test]
fn totals_for_a_key_use_the_key_and_time_index() {
    let store = Store::open_in_memory().unwrap();
    let conn = store.conn().unwrap();
    let sql = format!(
        "EXPLAIN QUERY PLAN SELECT {TOTALS} FROM ledger l WHERE l.key_id = 1 AND l.at >= 0"
    );

    let plan: String = conn.query_row(&sql, [], |row| row.get(3)).unwrap();

    assert!(plan.contains("USING INDEX ledger_by_key"), "{plan}");
}
