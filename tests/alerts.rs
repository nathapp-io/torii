//! What the operator is told, and when.

#[path = "alerts/accounts.rs"]
mod accounts;
#[path = "alerts/check.rs"]
mod check;
mod common;
#[path = "alerts/service.rs"]
mod service;
#[path = "alerts/told.rs"]
mod told;

use std::time::Duration;

use common::{FakeUpstream, TestGateway};
use told::Told;
use torii::alerts::Alerting;
use torii::clock::Clock;
use torii::limits::parse_rule;
use torii::refusals::Reason;
use torii::store::{KeyChange, LedgerRow};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

/// A rest after an error is short, so with few requests there is hardly ever
/// one to see; and a key that is refused has no rest at all.
#[tokio::test]
async fn limits_that_cannot_be_read_are_told() {
    let mut told = Told::new().await;
    told.key("default", "voice", &[]).await;
    let broken = "UPDATE gateway_keys SET limits = 'broken'";
    told.gateway.db.execute(broken, broken).await;

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "limits_unreadable");
    let text = "Key voice in default fails every request, as its limits cannot be read.";
    assert_eq!(first[0]["text"], text);
    assert!(told.over(61).await.is_empty());
}

/// A check that was slow puts the next one off, by an hour at most.
#[tokio::test]
async fn a_limit_is_told_when_nearly_full_and_when_reached_once_a_day() {
    let mut told = Told::new().await;
    let key = told.key("default", "voice", &["day:requests=10"]).await;
    told.use_key(key, 7).await;
    assert!(told.over(61).await.is_empty());

    told.use_key(key, 1).await;
    let near = told.over(61).await;
    told.use_key(key, 2).await;
    let reached = told.over(61).await;

    assert_eq!(
        near,
        ["Key voice in default has used 80% of its limit of 10 requests a day."]
    );
    let text = "Key voice in default has reached its limit of 10 requests a day. Its requests are \
                refused until 2027-01-16 00:00 UTC.";
    assert_eq!(reached, [text]);
    assert!(told.over(60).await.is_empty());
    told.gateway.clock.advance(DAY);
    told.use_key(key, 9).await;
    let next = told.over(61).await;
    assert_eq!(next.len(), 1, "{next:?}");
    assert!(next[0].contains("has used 90%"), "{next:?}");
}

#[tokio::test]
async fn a_shared_limit_and_another_percentage_are_told_too() {
    let mut told = Told::by("cat >> \"$0\"; echo >> \"$0\"", "limit_percent = 50").await;
    let rule = parse_rule("month:tokens=1000").unwrap();
    let store = told.gateway.store.clone();
    store.create_project("site", None, &[rule]).await.unwrap();
    store
        .create_project("off", None, &[parse_rule("day:requests=1").unwrap()])
        .await
        .unwrap();
    let key = told.key("site", "web", &[]).await;
    let off = told.key("off", "old", &["day:requests=1"]).await;
    store.set_project_enabled("off", false).await.unwrap();
    told.use_key(off, 5).await;
    let mut row = told.row(key);
    row.usage.input = Some(555);
    store.record(row);
    assert!(store.flush(MINUTE).await);

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "limit_near");
    assert_eq!(first[0]["project"], "site");
    assert_eq!(first[0]["limit"], "month:tokens=1000");
    let text = "Project site has used 55% of its limit of 1,000 tokens a month.";
    assert_eq!(first[0]["text"], text);
}

#[tokio::test]
async fn a_key_stopped_by_uncounted_use_is_told() {
    let mut told = Told::new().await;
    let key = told.key("default", "voice", &["day:cost=5"]).await;
    let since = Some(told.gateway.clock.now());
    let store = told.gateway.store.clone();
    store.set_key_uncounted(key, since).await.unwrap();
    store.record(LedgerRow {
        billable: true,
        ..told.row(key)
    });
    assert!(store.flush(MINUTE).await);

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "stopped");
    let text = "Key voice in default is stopped, as a request could not be counted. Its requests \
                are refused until 2027-01-16 00:00 UTC.";
    assert_eq!(first[0]["text"], text);
}

#[tokio::test]
async fn an_expiry_is_told_a_week_before_and_when_it_comes() {
    let mut told = Told::new().await;
    let now = told.gateway.clock.now();
    for (label, at) in [("trial", now + 7 * DAY + MINUTE), ("old", now - 8 * DAY)] {
        let key = told.key("default", label, &[]).await;
        let change = KeyChange {
            expires: Some(Some(at)),
            ..KeyChange::default()
        };
        told.gateway.store.edit_key(key, change).await.unwrap();
    }
    assert!(told.texts().await.is_empty());

    let soon = told.over(3).await;
    told.gateway.clock.advance(7 * DAY);
    let ended = told.over(3).await;

    assert_eq!(soon, ["Key trial in default expires 2027-01-22 08:01 UTC."]);
    let text = "Key trial in default expired 08:01 UTC. Its requests are refused.";
    assert_eq!(ended, [text]);
}

#[tokio::test]
async fn many_unknown_keys_are_told_once() {
    let mut told = Told::new().await;
    let refusals = told.gateway.state.refusals.clone();
    let now = told.gateway.clock.now();
    for _ in 0..19 {
        refusals.note(now, None, Reason::UnknownKey);
    }
    assert!(told.texts().await.is_empty());
    refusals.note(now, None, Reason::UnknownKey);

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "unknown_keys");
    let text = "20 requests came with a key that torii does not know since 08:00 UTC.";
    assert_eq!(first[0]["text"], text);
    refusals.note(now, None, Reason::UnknownKey);
    assert!(told.over(3).await.is_empty());
}

/// The rest is told all the same.
#[tokio::test]
async fn what_cannot_be_read_holds_nothing_else_up() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "secret").await;
    told.key("default", "voice", &["day:requests=10"]).await;
    let drop = "DROP TABLE ledger";
    told.gateway.db.execute(drop, drop).await;
    told.rest(1, HOUR);

    let said = told.over(4).await;

    assert_eq!(said.len(), 1, "{said:?}");
}

#[tokio::test]
async fn a_command_that_fails_is_tried_once_more() {
    // Fails the first time, and always for the second alert.
    let line =
        "t=$(cat); [ -e \"$0.once\" ] || { touch \"$0.once\"; exit 1; }; echo \"$t\" >> \"$0\"";
    let mut told = Told::by(line, "").await;
    told.gateway.account("prov", "main", "secret").await;
    told.rest(1, HOUR);
    // Seen now, and told after two minutes.
    assert!(told.texts().await.is_empty());
    assert!(told.over(2).await.is_empty());

    assert_eq!(told.over(1).await.len(), 1);
    assert!(told.over(3).await.is_empty());

    let mut never = Told::by("cat >/dev/null; echo x >> \"$0.tries\"; exit 1", "").await;
    never.gateway.account("prov", "main", "secret").await;
    never.rest(1, HOUR);
    never.over(10).await;
    let tries = std::fs::read_to_string(never.file.with_extension("tries")).unwrap();
    assert_eq!(tries.lines().count(), 2);
}

#[tokio::test]
async fn no_more_than_twenty_are_told_in_an_hour() {
    let mut told = Told::new().await;
    for n in 0..26 {
        let key = told
            .key("default", &format!("k{n}"), &["day:requests=1"])
            .await;
        told.use_key(key, 1).await;
    }

    assert_eq!(told.texts().await.len(), 20);
    assert!(told.over(50).await.is_empty());

    let later = told.over(20).await;
    assert_eq!(
        later,
        ["6 more alerts were held back, as there were too many in an hour."]
    );
}

#[tokio::test]
async fn without_a_command_nothing_is_kept() {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    let mut alerting = Alerting::default();

    alerting.look(&gateway.state).await;

    // Nothing to see but that it ends; the ledger was not read for it either.
    assert!(!alerting.is_on());
}
