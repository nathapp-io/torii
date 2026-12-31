//! `torii refused`: who was refused, why and how often.

use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use torii::clock::Clock;
use torii::refusals::Reason;

use super::support::*;

const HOUR: Duration = Duration::from_secs(3600);

#[tokio::test]
async fn refused_lists_keys_reasons_and_counts_the_most_first() {
    let (_upstream, gateway) = setup().await;
    let nothing = ok(&gateway, &["refused"]).await;
    assert_eq!(nothing.stdout, "no request was refused in that time\n");
    ok(&gateway, &["key", "create", "voice"]).await;
    ok(&gateway, &["key", "create", "gone"]).await;
    // The clock is at 08:00.
    let now = gateway.clock.now();
    let note = |at, key, reason, count| {
        for _ in 0..count {
            gateway.state.refusals.note(at, key, reason);
        }
    };
    note(now - 3 * HOUR, Some(1), Reason::Limit, 2);
    note(now, Some(1), Reason::Limit, 1);
    note(now - HOUR, None, Reason::UnknownKey, 5);
    note(now, Some(2), Reason::Expired, 1);
    note(now - 48 * HOUR, Some(1), Reason::Forbidden, 9);
    ok(&gateway, &["key", "delete", "2"]).await;

    let day = ok(&gateway, &["refused"]).await.stdout;
    let week = ok(&gateway, &["refused", "--since", "7d"]).await.stdout;

    let lines: Vec<Vec<&str>> = day
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    let expected = [
        ["KEY", "REASON", "COUNT", "LAST_HOUR"],
        ["-", "unknown_key", "5", "2027-01-15T07:00:00Z"],
        ["voice", "limit", "3", "2027-01-15T08:00:00Z"],
        ["#2", "expired", "1", "2027-01-15T08:00:00Z"],
    ];
    assert_eq!(lines, expected);
    assert_eq!(row(&week, "forbidden")[2], "9");
    let (_, body) = admin(&gateway, "GET", "/refusals?since=24h", "").await;
    let body: Value = serde_json::from_str(&body).unwrap();
    let first = json!({
        "key_id": null, "key": null, "reason": "unknown_key", "count": 5,
        "last_hour": "2027-01-15T07:00:00Z",
    });
    assert_eq!(body[0], first);
    assert!(now > UNIX_EPOCH);
}

#[tokio::test]
async fn a_time_that_is_none_is_refused() {
    let (_upstream, gateway) = setup().await;
    let ran = run_in(gateway.home.path(), &["refused", "--since", "soon"], b"").await;

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("`since`"), "{}", ran.stderr);
}
