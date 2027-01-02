//! An account's own limits that are nearly full.

use std::time::Duration;

use torii::clock::Clock;
use torii::quota::Limit;

use super::told::Told;
use super::{HOUR, MINUTE};

/// Has the provider say that the week of the account is this full, and resets
/// after `rest`.
fn say(told: &Told, id: i64, percent: f64, rest: Duration) {
    let now = told.gateway.clock.now();
    let source = told.gateway.state.config.providers["prov"].quota_source();
    let limit = Limit {
        name: "week".to_string(),
        percent,
        resets: Some(now + rest),
        seen: now,
    };
    let pool = &told.gateway.pool;
    pool.note_quota(pool.taken(id), source, vec![limit]);
}

#[tokio::test]
async fn a_nearly_full_one_is_told_once_until_it_resets() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "sk-marker").await;
    say(&told, 1, 79.9, 64 * HOUR);
    assert!(told.over(5).await.is_empty());

    say(&told, 1, 82.4, 64 * HOUR);
    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "quota_near");
    assert_eq!(first[0]["provider"], "prov");
    assert_eq!(first[0]["account"], "main");
    let text =
        "Account main of prov has used 82% of its week limit. It resets 2027-01-18 00:05 UTC.";
    assert_eq!(first[0]["text"], text);

    // The reset moves by seconds, the use falls below and rises again, and it is
    // spent: nothing of it is news.
    say(&told, 1, 90.0, 64 * HOUR + Duration::from_secs(20));
    assert!(told.over(2).await.is_empty());
    say(&told, 1, 70.0, 64 * HOUR - 2 * MINUTE);
    assert!(told.over(2).await.is_empty());
    say(&told, 1, 100.0, 64 * HOUR - 4 * MINUTE);
    assert!(told.over(2).await.is_empty());

    told.gateway.clock.advance(64 * HOUR);
    assert!(told.over(2).await.is_empty());
    say(&told, 1, 85.0, 168 * HOUR);
    assert_eq!(told.over(1).await.len(), 1, "it is another week");
}

/// Use may go on so fast that no look falls between the two.
#[tokio::test]
async fn a_new_period_is_told_although_the_last_one_was_full_a_moment_before() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "sk-marker").await;
    say(&told, 1, 82.0, 2 * HOUR);
    assert_eq!(told.texts().await.len(), 1);

    // The provider begins the week anew before its time.
    say(&told, 1, 85.0, 168 * HOUR);

    assert_eq!(told.over(1).await.len(), 1);
    assert!(told.over(150).await.is_empty(), "it is told once");
}

#[tokio::test]
async fn one_that_never_resets_is_told_again_only_after_it_was_raised() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "sk-marker").await;
    let source = told.gateway.state.config.providers["prov"].quota_source();
    let say = |told: &Told, percent| {
        let limit = Limit {
            name: "total".to_string(),
            percent,
            resets: None,
            seen: told.gateway.clock.now(),
        };
        let pool = &told.gateway.pool;
        pool.note_quota(pool.taken(1), source, vec![limit]);
    };

    say(&told, 82.0);
    let text = "Account main of prov has used 82% of its total limit. It never resets.";
    assert_eq!(told.texts().await, [text]);
    say(&told, 95.0);
    assert!(told.over(90).await.is_empty());
    say(&told, 40.0);
    assert!(told.over(1).await.is_empty());
    say(&told, 81.0);
    assert_eq!(told.over(1).await.len(), 1);
}

/// The weeks of two subscriptions may end at the same moment.
#[tokio::test]
async fn a_new_secret_is_told_of_anew() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "sk-marker").await;
    say(&told, 1, 82.0, 64 * HOUR);
    assert_eq!(told.texts().await.len(), 1);

    told.gateway.pool.clear(1);
    assert!(told.over(1).await.is_empty());
    say(&told, 1, 90.0, 64 * HOUR - MINUTE);

    assert_eq!(told.over(1).await.len(), 1);
}

#[tokio::test]
async fn it_goes_by_the_percentage_set_and_leaves_out_a_disabled_account() {
    let mut told = Told::by("cat >> \"$0\"; echo >> \"$0\"", "limit_percent = 50").await;
    for name in ["off", "one", "two"] {
        told.gateway.account("prov", name, "sk-marker").await;
    }
    let store = &told.gateway.store;
    let disabled = store.set_account_enabled(1, false, Some("disabled by operator"));
    assert!(disabled.await.unwrap());
    for id in 1..=3 {
        say(&told, id, 55.0, MINUTE * 90);
    }

    let texts = told.texts().await;

    let text = |name| {
        format!("Account {name} of prov has used 55% of its week limit. It resets 09:30 UTC.")
    };
    assert_eq!(texts, [text("one"), text("two")]);
}
