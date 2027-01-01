//! The rules that stop a scope whose request could not be counted.

use super::*;

/// A store holding one request of key 1, at `row_at`, that could not be
/// counted: billable with no token counts and no cost.
async fn one_uncounted(row_at: SystemTime) -> (TestDb, Store) {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    store.record(LedgerRow {
        at: row_at,
        usage: Usage::default(),
        cost_usd: None,
        billable: true,
        ..ledger_row()
    });
    assert!(store.flush(Duration::from_secs(10)).await);
    (db, store)
}

/// `stops` for a key alone, whose one uncounted request is at `row_at`.
async fn key_stops_at(
    rules: &[&str],
    row_at: SystemTime,
    since: SystemTime,
    now: SystemTime,
) -> Option<String> {
    let rules: Vec<LimitRule> = rules.iter().map(|text| rule(text)).collect();
    let (_db, store) = one_uncounted(row_at).await;
    let watched = [Watched {
        scope: Scope::Key(1),
        rules: &rules,
        since,
    }];
    let stopped = stops(&store, &watched, now).await.unwrap();
    stopped[0].as_ref().map(|stop| stop.rule.to_string())
}

/// `key_stops_at` for a key whose uncounted request is at `WEDNESDAY`.
async fn key_stops(rules: &[&str], since: SystemTime, now: SystemTime) -> Option<String> {
    key_stops_at(rules, at(WEDNESDAY), since, now).await
}

/// AC-11: a token rule of the longer window is the one that stops.
#[tokio::test]
async fn stops_picks_the_longest_window() {
    let now = at(WEDNESDAY + 1);

    let stopped = key_stops(
        &["day:tokens=1000", "month:tokens=9000"],
        at(WEDNESDAY),
        now,
    )
    .await;

    assert_eq!(stopped.as_deref(), Some("month tokens 9000"));
}

/// AC-12: of two rules of the same window, tokens stop before cost.
#[tokio::test]
async fn stops_breaks_a_tie_in_favour_of_tokens() {
    let now = at(WEDNESDAY + 1);

    let stopped = key_stops(&["day:cost=5", "day:tokens=1000"], at(WEDNESDAY), now).await;

    assert_eq!(stopped.as_deref(), Some("day tokens 1000"));
}

/// Of two rules that end together, the shorter window is the one that stops.
#[tokio::test]
async fn stops_breaks_a_tie_in_favour_of_the_shorter_window() {
    // Sunday 2027-01-31 15:30:45 UTC: the day and the month end together.
    let now = at(1_801_409_445);
    let rules = ["day:tokens=1000", "month:tokens=9000"];

    let stopped = key_stops_at(&rules, now, now, now).await;

    assert_eq!(stopped.as_deref(), Some("day tokens 1000"));
}

#[tokio::test]
async fn a_requests_rule_never_stops_a_scope() {
    let now = at(WEDNESDAY + 1);

    let stopped = key_stops(&["day:requests=1"], at(WEDNESDAY), now).await;

    assert_eq!(stopped, None);
}

#[tokio::test]
async fn an_uncounted_request_before_the_setting_does_not_stop() {
    let now = at(WEDNESDAY + 2);

    let stopped = key_stops(&["day:tokens=1000"], at(WEDNESDAY + 1), now).await;

    assert_eq!(stopped, None);
}

/// A requests rule cannot stop, so the ledger is not read for it.
#[tokio::test]
async fn stops_does_not_ask_the_database_when_no_rule_can_stop() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    db.execute("DROP TABLE ledger", "DROP TABLE ledger").await;
    let rules = [rule("day:requests=1")];
    let watched = [Watched {
        scope: Scope::Key(1),
        rules: &rules,
        since: at(WEDNESDAY),
    }];

    let stopped = stops(&store, &watched, at(WEDNESDAY + 1)).await;

    assert_eq!(stopped.unwrap(), vec![None]);
}

#[tokio::test]
async fn stops_fails_when_the_ledger_cannot_be_read() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    db.execute("DROP TABLE ledger", "DROP TABLE ledger").await;
    let rules = [rule("day:tokens=1000")];
    let watched = [Watched {
        scope: Scope::Key(1),
        rules: &rules,
        since: at(WEDNESDAY),
    }];

    let stopped = stops(&store, &watched, at(WEDNESDAY + 1)).await;

    assert!(stopped.is_err());
}

/// What the requests lacked, which the rule alone does not say.
#[tokio::test]
async fn a_stop_says_what_the_requests_lacked() {
    let now = at(WEDNESDAY + 1);
    let silent = LedgerRow {
        at: at(WEDNESDAY),
        usage: Usage::default(),
        cost_usd: None,
        billable: true,
        ..ledger_row()
    };
    let no_price = LedgerRow {
        usage: Usage {
            input: Some(5),
            ..Usage::default()
        },
        ..silent.clone()
    };
    // Such as a reply that names its cost alone.
    let cost_alone = LedgerRow {
        cost_usd: Some(0.5),
        ..silent.clone()
    };
    for (rows, rules, why) in [
        (vec![&silent], "day:cost=5", Lacked::Usage),
        (vec![&no_price], "day:cost=5", Lacked::Price),
        (vec![&no_price, &cost_alone], "day:cost=5", Lacked::Price),
        (vec![&silent, &cost_alone], "day:cost=5", Lacked::Usage),
        (vec![&no_price, &silent], "day:tokens=5", Lacked::Usage),
    ] {
        let db = TestDb::temporary().await;
        let store = db.store().await;
        for row in &rows {
            store.record((*row).clone());
        }
        let rules = [rule(rules)];
        let watched = [Watched {
            scope: Scope::Key(1),
            rules: &rules,
            since: at(WEDNESDAY),
        }];

        let stopped = stops(&store, &watched, now).await.unwrap();

        assert_eq!(stopped[0].as_ref().unwrap().lacked, why, "{rows:?}");
    }
}
