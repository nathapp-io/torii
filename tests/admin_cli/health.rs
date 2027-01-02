//! `torii health`: what the caller of a request never sees.

use std::time::Duration;

use serde_json::Value;
use torii::attempts::Came;
use torii::clock::Clock;

use super::support::*;

const HOUR: Duration = Duration::from_secs(3600);

fn cells(table: &str) -> Vec<Vec<&str>> {
    let lines = table.lines();
    lines
        .map(|line| line.split_whitespace().collect())
        .collect()
}

#[tokio::test]
async fn a_failing_account_shows_although_the_caller_got_its_reply() {
    let (upstream, gateway) = setup().await;
    let nothing = ok(&gateway, &["health"]).await;
    assert!(nothing.stdout.contains("there are no accounts"));
    add_account(&gateway, "prov", "one", "sk-marker").await;
    add_account(&gateway, "prov", "two", "sk-marker").await;
    let key = gateway.key("voice").await;
    // Three times, until the next account is tried.
    for status in [503, 503, 503, 200] {
        answer(&upstream, status, "{}");
    }
    assert_eq!(proxy(&gateway, &key, "prov").await, 200);

    let shown = ok(&gateway, &["health"]).await.stdout;

    let lines = cells(&shown);
    let header = [
        "PROVIDER",
        "ACCOUNT",
        "ATTEMPTS",
        "FAILED",
        "QUOTA",
        "REFUSED",
        "ERRORS",
        "NO_REPLY",
        "REJECTED",
        "UNANSWERED",
        "USUAL_MS",
        "SLOW_MS",
    ];
    assert_eq!(lines[0], header);
    let one = "prov one 3 100.0% 0 0 3 0 0 0 - -";
    assert_eq!(lines[1].join(" "), one);
    let two = "prov two 1 0.0% 0 0 0 0 0 0";
    assert_eq!(lines[2][..10].join(" "), two);
    assert!(lines[2][10].parse::<u64>().is_ok(), "{shown}");
    assert_eq!(lines[3][..4].join(" "), "prov (all) 4 75.0%");
    assert!(!shown.contains("sk-marker"));
}

#[tokio::test]
async fn json_has_the_same_shape_for_one_account_and_for_more() {
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-marker").await;

    let printed = ok(&gateway, &["health", "--json"]).await.stdout;

    let printed: Value = serde_json::from_str(&printed).unwrap();
    let provider = &printed[0];
    assert_eq!(provider["provider"], "prov");
    assert_eq!(provider["all"]["attempts"], 0);
    assert_eq!(provider["all"]["failed_percent"], Value::Null);
    assert_eq!(provider["accounts"][0]["name"], "one");
    assert_eq!(provider["accounts"][0]["usual_ms"], Value::Null);
}

#[tokio::test]
async fn since_says_how_far_back() {
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-marker").await;
    let now = gateway.clock.now();
    let attempts = &gateway.state.attempts;
    attempts.note(now - 30 * HOUR, 1, Came::Quota, None);
    attempts.note(now, 1, Came::Ok, Some(Duration::from_secs(1)));

    let day = ok(&gateway, &["health"]).await.stdout;
    let more = ok(&gateway, &["health", "--since", "2d"]).await.stdout;
    let far = run_in(gateway.home.path(), &["health", "--since", "91d"], b"").await;

    assert_eq!(cells(&day)[1][2..5], ["1", "0.0%", "0"]);
    assert_eq!(cells(&more)[1][2..5], ["2", "50.0%", "1"]);
    assert_eq!(far.code, Some(1));
    assert!(far.stderr.contains("at most 90 days"), "{}", far.stderr);
}

#[tokio::test]
async fn a_rare_failure_does_not_read_as_none() {
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-marker").await;
    let now = gateway.clock.now();
    for _ in 0..3999 {
        gateway.state.attempts.note(now, 1, Came::Ok, None);
    }
    gateway.state.attempts.note(now, 1, Came::Error, None);

    let shown = ok(&gateway, &["health"]).await.stdout;

    assert_eq!(cells(&shown)[1][3], "<0.1%");
}

/// It is gone from the other lists too.
#[tokio::test]
async fn a_deleted_account_is_not_shown() {
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-marker").await;
    add_account(&gateway, "prov", "two", "sk-marker").await;
    let now = gateway.clock.now();
    gateway.state.attempts.note(now, 1, Came::Ok, None);
    gateway.store.delete_account(1).await.unwrap();

    let shown = ok(&gateway, &["health"]).await.stdout;

    assert_eq!(cells(&shown).len(), 2, "{shown}");
    assert_eq!(cells(&shown)[1][1], "two");
}
