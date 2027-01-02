use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::store::{LedgerRow, Scope};
use crate::testdb::TestDb;
use crate::usage::Usage;
use crate::wire::Wire;

mod stopped;

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn rule(text: &str) -> LimitRule {
    parse_rule(text).unwrap()
}

/// `(now, start, end)` in seconds since 1970.
fn assert_windows(window: Window, cases: &[(u64, u64, u64)]) {
    for &(now, start, end) in cases {
        assert_eq!(window_start(window, at(now)), at(start), "{window:?} {now}");
        assert_eq!(window_end(window, at(now)), at(end), "{window:?} {now}");
    }
}

// Wednesday 2027-01-13 15:30:45 UTC.
const WEDNESDAY: u64 = 1_799_854_245;

#[test]
fn a_day_runs_from_midnight_to_midnight() {
    assert_windows(
        Window::Day,
        &[
            (WEDNESDAY, 1_799_798_400, 1_799_884_800),
            // Monday 2027-01-11 00:00:00 exactly.
            (1_799_625_600, 1_799_625_600, 1_799_712_000),
        ],
    );
}

#[test]
fn a_week_starts_on_monday() {
    assert_windows(
        Window::Week,
        &[
            (WEDNESDAY, 1_799_625_600, 1_800_230_400),
            (1_799_625_600, 1_799_625_600, 1_800_230_400),
            // Sunday 23:59:59 is still in the week.
            (1_800_230_399, 1_799_625_600, 1_800_230_400),
            // A week over the year's end: Monday 2027-12-27 to 2028-01-03.
            (1_830_297_600, 1_829_865_600, 1_830_470_400),
            // 1970 began on a Thursday; nothing starts before 1970.
            (0, 0, 345_600),
        ],
    );
}

#[test]
fn month_window_on_2100_march_15_starts_march_first() {
    assert_eq!(
        window_start(Window::Month, at(4_108_752_000)),
        at(4_107_542_400)
    );
}

#[test]
fn a_month_runs_from_the_first_to_the_next_first() {
    assert_windows(
        Window::Month,
        &[
            (WEDNESDAY, 1_798_761_600, 1_801_440_000),
            // The first of a month, at midnight.
            (1_801_440_000, 1_801_440_000, 1_803_859_200),
            // The last hour of a 28-day February.
            (1_803_855_600, 1_801_440_000, 1_803_859_200),
            // 29 February of a leap year.
            (1_835_438_400, 1_832_976_000, 1_835_481_600),
            // The last second of a year.
            (1_830_297_599, 1_827_619_200, 1_830_297_600),
        ],
    );
}

#[test]
fn a_time_within_a_second_is_in_that_day() {
    let just_before = at(1_799_884_800) - Duration::from_millis(1);

    assert_eq!(window_start(Window::Day, just_before), at(1_799_798_400));
}

#[test]
fn parse_rule_accepts_each_window_and_metric() {
    let cases = [
        ("day:requests=500", Window::Day, Metric::Requests, 500.0),
        ("month:cost=20", Window::Month, Metric::CostUsd, 20.0),
        ("week:tokens=5000000", Window::Week, Metric::Tokens, 5e6),
        ("day:cost=0.5", Window::Day, Metric::CostUsd, 0.5),
    ];
    for (text, window, metric, ceiling) in cases {
        let expected = LimitRule {
            window,
            metric,
            ceiling,
        };
        assert_eq!(parse_rule(text), Ok(expected), "{text}");
    }
}

#[test]
fn parse_rule_rejects_anything_else() {
    for text in [
        "hour:requests=1",
        "day:requests=-1",
        "day:requests=abc",
        "day:requests=0",
        "day:requests=inf",
        "day:requests=NaN",
        "day:requests=1e999",
        "day:requests=",
        "day:request=1",
        "day:CostUsd=1",
        "Day:requests=1",
        "day=1",
        "requests=1",
        "day:requests",
        " day:requests=1",
        "",
    ] {
        assert!(parse_rule(text).is_err(), "{text:?}");
    }
}

#[test]
fn a_rule_prints_without_a_trailing_point_zero() {
    for (text, shown) in [
        ("day:requests=2", "day requests 2"),
        ("week:tokens=5000000", "week tokens 5000000"),
        ("month:cost=20.0", "month cost 20"),
        ("month:cost=0.25", "month cost 0.25"),
    ] {
        assert_eq!(rule(text).to_string(), shown);
    }
}

fn ledger_row() -> LedgerRow {
    LedgerRow {
        at: at(WEDNESDAY),
        key_id: 1,
        project_id: 7,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::AnthropicMessages,
        model: None,
        status: 200,
        latency_ms: 1,
        completed: true,
        usage: Usage {
            input: Some(10),
            ..Usage::default()
        },
        cost_usd: Some(1.0),
        billable: false,
        provider_request_id: None,
    }
}

/// A store holding one request of key 1 at `WEDNESDAY`: 10 tokens, 1 USD.
async fn one_request() -> (TestDb, Store) {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    store.record(ledger_row());
    (db, store)
}

/// `check` for a key alone, giving the rule that was reached.
async fn key_check(store: &Store, rules: &[LimitRule], now: SystemTime) -> Option<LimitRule> {
    let key = Rules {
        scope: Scope::Key(1),
        rules,
    };
    let project = Rules {
        scope: Scope::Project(7),
        rules: &[],
    };
    let reached = check(store, key, project, now).await.unwrap();
    reached.map(|reached| reached.rule)
}

/// What `check` reports for these rules just after that request.
async fn hit(rules: &[&str]) -> Option<String> {
    let rules: Vec<LimitRule> = rules.iter().map(|text| rule(text)).collect();
    let (_db, store) = one_request().await;
    let found = key_check(&store, &rules, at(WEDNESDAY + 1)).await;
    found.map(|rule| rule.to_string())
}

#[tokio::test]
async fn a_rule_trips_at_its_ceiling() {
    for metric in ["requests=1", "tokens=10", "cost=1", "tokens=9"] {
        assert!(hit(&[&format!("day:{metric}")]).await.is_some(), "{metric}");
    }
    assert_eq!(
        hit(&["day:requests=2", "day:tokens=11", "day:cost=1.5"]).await,
        None
    );
    assert_eq!(hit(&[]).await, None);
}

#[tokio::test]
async fn an_earlier_window_does_not_count() {
    let rules = [rule("day:requests=1")];

    let next_day = at(1_799_884_800);

    let (_db, store) = one_request().await;

    assert_eq!(key_check(&store, &rules, next_day).await, None);
}

#[tokio::test]
async fn the_window_that_ends_last_is_reported() {
    let rules = ["day:requests=1", "month:requests=1", "week:requests=1"];

    assert_eq!(hit(&rules).await.as_deref(), Some("month requests 1"));
    assert_eq!(
        hit(&[rules[0], rules[2]]).await.as_deref(),
        Some("week requests 1")
    );
}

#[tokio::test]
async fn a_week_can_end_after_its_month() {
    let rules = [rule("month:requests=1"), rule("week:requests=1")];
    // Thursday 2027-12-30: the month ends on 1 January, the week on the 3rd.
    let now = at(1_830_124_800);
    let (_db, store) = one_request().await;
    let row = LedgerRow {
        at: now,
        ..ledger_row()
    };
    store.record(row);

    assert_eq!(key_check(&store, &rules, now).await, Some(rules[1].clone()));
}

#[tokio::test]
async fn a_tie_is_broken_by_metric() {
    let all = ["day:cost=1", "day:tokens=1", "day:requests=1"];

    assert_eq!(hit(&all).await.as_deref(), Some("day requests 1"));
    assert_eq!(hit(&all[..2]).await.as_deref(), Some("day tokens 1"));
}

#[tokio::test]
async fn the_window_that_ends_last_wins_across_both_sets() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let project = store.create_project("p", None, &[]).await.unwrap().id;
    let made = store.create_key_in("p", "a", None, &[]);
    let key_id = made.await.unwrap().0.id;
    store.record(LedgerRow {
        key_id,
        project_id: project,
        ..ledger_row()
    });
    assert!(store.flush(Duration::from_secs(10)).await);
    let (of_key, of_project) = (Scope::Key(key_id), Scope::Project(project));
    let cases = [
        ("month:requests=1", "day:requests=1", of_key),
        ("day:requests=1", "month:requests=1", of_project),
        // The same window: the key's, whatever the metrics are.
        ("day:tokens=1", "day:requests=1", of_key),
    ];
    for (keys, projects, winner) in cases {
        let (keys, projects) = ([rule(keys)], [rule(projects)]);
        let key = Rules {
            scope: of_key,
            rules: &keys,
        };
        let shared = Rules {
            scope: of_project,
            rules: &projects,
        };

        let reached = check(&store, key, shared, at(WEDNESDAY + 1)).await;

        let rules = if winner == of_key { &keys } else { &projects };
        let expected = Reached {
            scope: winner,
            rule: rules[0].clone(),
        };
        assert_eq!(reached.unwrap(), Some(expected), "{keys:?} {projects:?}");
    }
}

#[tokio::test]
async fn regression_decimal_cost_at_the_ceiling() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for cost in [0.1, 0.7] {
        store.record(LedgerRow {
            cost_usd: Some(cost),
            ..ledger_row()
        });
        assert!(store.flush(Duration::from_secs(5)).await);
    }
    let now = at(WEDNESDAY + 1);
    assert!(
        key_check(&store, &[rule("day:cost=0.80")], now)
            .await
            .is_some()
    );
    assert!(
        key_check(&store, &[rule("day:cost=0.800000001")], now)
            .await
            .is_none()
    );
    assert!(!rule("day:cost=0.000000000001").is_reached_by(0.0));
}

#[tokio::test]
async fn many_small_charges_reach_the_exact_daily_budget() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let (key, _) = store.create_key("meter", None).await.unwrap();
    let columns = "(at,key_id,provider,wire,status,latency_ms,completed,cost_usd,uid)";
    let values = format!(
        "SELECT {}, {}, 'prov', 'opaque', 200, 1, TRUE, 0.00001, CAST(i AS TEXT) FROM series",
        WEDNESDAY * 1000,
        key.id
    );
    let sqlite = format!(
        "WITH RECURSIVE series(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM series WHERE i<100000)
         INSERT INTO ledger {columns} {values}"
    );
    let postgres = format!(
        "INSERT INTO ledger {columns} WITH series AS (SELECT generate_series(1,100000) AS i) {values}"
    );
    db.execute(&sqlite, &postgres).await;
    let start = window_start(Window::Day, at(WEDNESDAY));
    let totals = store
        .totals(&[(Scope::Key(key.id), start), (Scope::Project(1), start)])
        .await
        .unwrap();
    for t in totals {
        assert_eq!(t.requests, 100000);
        assert_eq!(t.cost_usd, 1.0);
        assert!(rule("day:cost=1").reached(&t));
        assert!(!rule("day:cost=1.000000000001").reached(&t));
    }
}

#[tokio::test]
async fn queued_and_stored_charges_round_once_per_request() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for count in [1, 7, 92] {
        for _ in 0..count {
            store.record(LedgerRow {
                cost_usd: Some(0.0100000000001),
                ..ledger_row()
            });
        }
        let starts = [(Scope::Key(1), at(WEDNESDAY)), (Scope::Key(1), at(0))];
        let before = store.totals(&starts).await.unwrap();
        assert!(store.flush(Duration::from_secs(5)).await);
        let after = store.totals(&starts).await.unwrap();
        assert_eq!(before, after);
        for total in after {
            assert_eq!(total.cost_usd, total.requests as f64 / 100.0);
            assert_eq!(rule("day:cost=1").reached(&total), count == 92);
        }
    }
}
