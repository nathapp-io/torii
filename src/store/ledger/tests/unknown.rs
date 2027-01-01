//! The requests that reported no usage.

use super::*;

/// The requests without reported usage, of every key that has any.
async fn unknown(store: &Store) -> u64 {
    let rows = store.report(GroupBy::Provider, at(0)).await.unwrap();
    rows.iter().map(|row| row.unknown_usage).sum()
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
    };
    assert_eq!(got, expected);
    assert_eq!(unknown(&store).await, 3);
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

    assert_eq!(unknown(&store).await, 1);
}
