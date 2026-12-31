//! `torii key uncounted` and `torii project uncounted`, and what the listings
//! and the admin routes show of them.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tracing::subscriber::NoSubscriber;

use super::common::{FakeUpstream, TestGateway};
use super::support::*;

/// A gateway with an account at the priced provider `prov`.
async fn ready() -> (FakeUpstream, TestGateway) {
    let (upstream, gateway) = setup().await;
    gateway.account("prov", "one", "sk-marker").await;
    (upstream, gateway)
}

fn created(ran: &Ran) -> String {
    ran.stdout.trim_end().to_string()
}

fn header_of(table: &str) -> Vec<String> {
    let header = table.lines().next().unwrap();
    header.split_whitespace().map(Into::into).collect()
}

fn last_cell(table: &str, word: &str) -> String {
    row(table, word).pop().unwrap()
}

/// A request answered with no usage: an uncounted row.
async fn uncounted_request(upstream: &FakeUpstream, gateway: &TestGateway, key: &str) {
    answer(upstream, 200, "{}");
    assert_eq!(proxy(gateway, key, "prov").await, 200);
}

/// A key with `day:tokens=1000`, set to refuse, stopped by an uncounted request.
async fn stopped_key(upstream: &FakeUpstream, gateway: &TestGateway) -> String {
    let args = ["key", "create", "a", "--limit", "day:tokens=1000"];
    let key = created(&ok(gateway, &args).await);
    ok(gateway, &["key", "uncounted", "1", "refuse"]).await;
    uncounted_request(upstream, gateway, &key).await;
    key
}

/// AC-1: the listing shows the setting, in a column of its own.
#[tokio::test]
async fn key_list_shows_the_setting_in_the_uncounted_column() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a"]).await;
    let before = ok(&gateway, &["key", "list"]).await;

    let at = header_of(&before.stdout)
        .iter()
        .position(|name| name == "UNCOUNTED")
        .unwrap();
    assert_eq!(row(&before.stdout, "a")[at], "allow");

    ok(&gateway, &["key", "uncounted", "1", "refuse"]).await;
    let after = ok(&gateway, &["key", "list"]).await;

    assert_eq!(row(&after.stdout, "a")[at], "refuse");
}

/// AC-2: a key stopped by a day rule shows the end of its window.
#[tokio::test]
async fn key_list_shows_the_end_of_the_window_that_stops_the_key() {
    let (upstream, gateway) = ready().await;
    let _key = stopped_key(&upstream, &gateway).await;

    let list = ok(&gateway, &["key", "list"]).await;

    let stopped = "stopped until 2027-01-16T00:00:00Z";
    assert!(list.stdout.contains(stopped), "{}", list.stdout);
}

/// AC-3: a project stopped by a day rule shows the end of its window.
#[tokio::test]
async fn project_list_shows_the_end_of_the_window_that_stops_the_project() {
    let (upstream, gateway) = ready().await;
    let args = ["project", "create", "app", "--limit", "day:tokens=1000"];
    ok(&gateway, &args).await;
    let args = ["key", "create", "a", "--project", "app"];
    let key = created(&ok(&gateway, &args).await);
    ok(&gateway, &["project", "uncounted", "app", "refuse"]).await;
    uncounted_request(&upstream, &gateway, &key).await;

    let list = ok(&gateway, &["project", "list"]).await;

    let stopped = "stopped until 2027-01-16T00:00:00Z";
    assert!(list.stdout.contains(stopped), "{}", list.stdout);
}

/// AC-4: `allow` lets a stopped key go on.
#[tokio::test]
async fn allow_lets_a_stopped_key_go_on() {
    let (upstream, gateway) = ready().await;
    let key = stopped_key(&upstream, &gateway).await;
    answer(&upstream, 200, "{}");
    assert_eq!(proxy(&gateway, &key, "prov").await, 429);

    ok(&gateway, &["key", "uncounted", "1", "allow"]).await;
    answer(&upstream, 200, "{}");

    assert_eq!(proxy(&gateway, &key, "prov").await, 200);
}

/// AC-5: setting `refuse` again after the clock moved on lets the key go on.
#[tokio::test]
async fn refuse_again_after_the_clock_moved_on_lets_a_stopped_key_go_on() {
    let (upstream, gateway) = ready().await;
    let key = stopped_key(&upstream, &gateway).await;
    answer(&upstream, 200, "{}");
    assert_eq!(proxy(&gateway, &key, "prov").await, 429);

    gateway.clock.advance(Duration::from_secs(1));
    ok(&gateway, &["key", "uncounted", "1", "refuse"]).await;
    answer(&upstream, 200, "{}");

    assert_eq!(proxy(&gateway, &key, "prov").await, 200);
}

/// Stop a project through one key and verify that both of its keys are refused.
async fn stopped_project(upstream: &FakeUpstream, gateway: &TestGateway) -> [String; 2] {
    ok(
        gateway,
        &["project", "create", "app", "--limit", "day:tokens=1000"],
    )
    .await;
    let first = created(&ok(gateway, &["key", "create", "a", "--project", "app"]).await);
    let second = created(&ok(gateway, &["key", "create", "b", "--project", "app"]).await);
    ok(gateway, &["project", "uncounted", "app", "refuse"]).await;
    uncounted_request(upstream, gateway, &first).await;
    for key in [&first, &second] {
        assert_eq!(proxy(gateway, key, "prov").await, 429);
    }
    [first, second]
}

/// Project recovery with `allow` releases every key, not just the offending key.
#[tokio::test]
async fn allow_lets_a_stopped_project_go_on() {
    let (upstream, gateway) = ready().await;
    let keys = stopped_project(&upstream, &gateway).await;

    ok(&gateway, &["project", "uncounted", "app", "allow"]).await;

    // Even further uncounted requests must no longer stop the project.
    for key in &keys {
        uncounted_request(&upstream, &gateway, key).await;
    }
    uncounted_request(&upstream, &gateway, &keys[0]).await;
}

/// Renewing `refuse` resets the project's timestamp without disabling refusal.
#[tokio::test]
async fn refuse_again_after_the_clock_moved_on_lets_a_stopped_project_go_on() {
    let (upstream, gateway) = ready().await;
    let keys = stopped_project(&upstream, &gateway).await;

    // Stay inside the same day window so window expiry cannot mask a stale timestamp.
    gateway.clock.advance(Duration::from_secs(1));
    ok(&gateway, &["project", "uncounted", "app", "refuse"]).await;

    for key in &keys {
        answer(&upstream, 200, WITH_USAGE);
        assert_eq!(proxy(&gateway, key, "prov").await, 200);
    }
    uncounted_request(&upstream, &gateway, &keys[0]).await;
    assert_eq!(proxy(&gateway, &keys[1], "prov").await, 429);
}

/// AC-6: a project's setting shows in its last column, and warns when nothing
/// counts toward it.
#[tokio::test]
async fn project_list_shows_the_setting_in_the_uncounted_column() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["project", "create", "app"]).await;

    let set = ok(&gateway, &["project", "uncounted", "app", "refuse"]).await;
    let list = ok(&gateway, &["project", "list"]).await;

    let warning = "warning: there is no token or cost limit here, so nothing will be refused";
    assert!(set.stderr.contains(warning), "{}", set.stderr);
    assert_eq!(header_of(&list.stdout).last().unwrap(), "UNCOUNTED");
    assert_eq!(last_cell(&list.stdout, "app"), "refuse");
}

/// AC-7: an unknown key or project is named as such.
#[tokio::test]
async fn an_unknown_key_or_project_is_refused() {
    let (_upstream, gateway) = setup().await;
    let home = gateway.home.path();

    let key = run_in(home, &["key", "uncounted", "99", "refuse"], b"").await;
    let project = run_in(home, &["project", "uncounted", "nobody", "refuse"], b"").await;

    assert_eq!(key.code, Some(1));
    assert!(key.stderr.contains("no such key"), "{}", key.stderr);
    assert_eq!(project.code, Some(1));
    assert!(
        project.stderr.contains("no such project"),
        "{}",
        project.stderr
    );
}

/// AC-8: a value that is neither `allow` nor `refuse` prints the usage.
#[tokio::test]
async fn a_setting_that_is_not_allow_or_refuse_prints_the_usage() {
    let (_upstream, gateway) = setup().await;
    let args = ["key", "uncounted", "1", "maybe"];

    let ran = run_in(gateway.home.path(), &args, b"").await;

    assert_eq!(ran.code, Some(2));
    let named = "torii key uncounted <id> allow|refuse";
    assert!(ran.stderr.contains(named), "{}", ran.stderr);
}

/// AC-9: a key without a token or cost limit is warned about.
#[tokio::test]
async fn refusing_on_a_key_without_counted_limits_is_warned_about() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a"]).await;

    let ran = ok(&gateway, &["key", "uncounted", "1", "refuse"]).await;

    assert_eq!(ran.stdout, "");
    let warning = "warning: there is no token or cost limit here, so nothing will be refused\n";
    assert_eq!(ran.stderr, warning);
}

/// AC-10: a cost limit with an unpriced provider is warned about.
#[tokio::test]
async fn refusing_on_a_cost_limit_warns_about_an_unpriced_provider() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a", "--limit", "day:cost=5"]).await;

    let ran = ok(&gateway, &["key", "uncounted", "1", "refuse"]).await;

    let warning = "warning: provider other has no prices configured, so a request to it \
                   stops requests here unless its reply says what was billed\n";
    assert_eq!(ran.stderr, warning);
}

/// AC-12: unreadable limits leave a stopped key without a `stopped_until`.
#[tokio::test]
async fn a_stopped_key_whose_limits_cannot_be_read_has_no_stopped_until() {
    let (upstream, gateway) = ready().await;
    let _key = stopped_key(&upstream, &gateway).await;
    let (_, before) = admin(&gateway, "GET", "/keys", "").await;
    let before: Value = serde_json::from_str(&before).unwrap();
    assert!(before[0]["stopped_until"].is_string(), "{before}");

    let damage = "UPDATE gateway_keys SET limits = 'x' WHERE id = 1";
    gateway.db.execute(damage, damage).await;
    let (status, listed) = admin(&gateway, "GET", "/keys", "").await;

    assert_eq!(status, 200);
    let listed: Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed[0]["stopped_until"], Value::Null, "{listed}");
    assert_eq!(listed[0]["uncounted"], "refuse");
    assert_eq!(listed[0]["limits"], json!(["unreadable"]));
}

/// AC-13: a key is not marked for its project's stop, and a cost limit on a
/// project warns about an unpriced provider.
#[tokio::test]
async fn a_key_whose_project_is_stopped_is_not_marked_itself() {
    let (upstream, gateway) = ready().await;
    let args = ["project", "create", "app", "--limit", "day:cost=5"];
    ok(&gateway, &args).await;
    let args = ["key", "create", "a", "--project", "app"];
    let key = created(&ok(&gateway, &args).await);
    let set = ok(&gateway, &["project", "uncounted", "app", "refuse"]).await;
    uncounted_request(&upstream, &gateway, &key).await;

    let warning = "warning: provider other has no prices configured, so a request to it \
                   stops requests here unless its reply says what was billed";
    assert!(set.stderr.contains(warning), "{}", set.stderr);
    let (_, projects) = admin(&gateway, "GET", "/projects", "").await;
    let projects: Value = serde_json::from_str(&projects).unwrap();
    let app = projects.as_array().unwrap();
    let app = app.iter().find(|project| project["name"] == "app").unwrap();
    assert_eq!(app["stopped_until"], "2027-01-16T00:00:00Z", "{projects}");
    let (_, keys) = admin(&gateway, "GET", "/keys", "").await;
    let keys: Value = serde_json::from_str(&keys).unwrap();

    assert_eq!(keys[0]["stopped_until"], Value::Null, "{keys}");
}

/// AC-15: an unreadable ledger fails the listing when something is refused.
#[tokio::test]
async fn when_the_ledger_is_gone_a_listing_of_a_stopped_key_fails() {
    let (_upstream, gateway) = setup().await;
    let args = ["key", "create", "a", "--limit", "day:tokens=1000"];
    ok(&gateway, &args).await;
    let refuse = r#"{"uncounted":"refuse"}"#;
    let (set, reply) = admin(&gateway, "PUT", "/keys/1/uncounted", refuse).await;
    assert_eq!(set, 200, "{reply}");
    let drop = "DROP TABLE ledger";
    gateway.db.execute(drop, drop).await;

    let (status, reply) = admin(&gateway, "GET", "/keys", "").await;

    assert_eq!(status, 500, "{reply}");
}

/// AC-11's route: another value is refused, and so are unknown scopes.
#[tokio::test]
async fn the_route_refuses_another_value_and_unknown_scopes() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a"]).await;
    let refuse = r#"{"uncounted":"refuse"}"#;
    let cases = [
        ("/keys/1/uncounted", r#"{"uncounted":"maybe"}"#, 400),
        ("/keys/9/uncounted", refuse, 404),
        ("/projects/nobody/uncounted", refuse, 404),
    ];
    let named = ["valid for this route", "no such key", "no such project"];

    for ((target, body, status), named) in cases.into_iter().zip(named) {
        let (found, reply) = admin(&gateway, "PUT", target, body).await;

        assert_eq!(found, status, "{target}: {reply}");
        assert!(reply.contains(named), "{target}: {reply}");
    }
}

/// Listings have no cap on the number of scopes watched for uncounted use.
#[tokio::test]
async fn listings_support_more_than_500_refuse_scopes() {
    use torii::clock::Clock;
    use torii::limits::parse_rule;
    let gateway = TestGateway::start_on_sqlite("").await;
    let rules = [parse_rule("day:tokens=1000").unwrap()];
    for n in 0..501 {
        let name = format!("app-{n}");
        gateway
            .store
            .create_project(&name, None, &rules)
            .await
            .unwrap();
        gateway
            .store
            .set_project_uncounted(&name, Some(gateway.clock.now()))
            .await
            .unwrap();
        let (key, _) = gateway
            .store
            .create_key_in(&name, &name, None, &rules)
            .await
            .unwrap();
        gateway
            .store
            .set_key_uncounted(key.id, Some(gateway.clock.now()))
            .await
            .unwrap();
    }
    for target in ["/keys", "/projects"] {
        let (status, body) = admin(&gateway, "GET", target, "").await;
        assert_eq!(status, 200, "{target}: {body}");
        let rows: Value = serde_json::from_str(&body).unwrap();
        assert!(rows.as_array().unwrap().len() >= 501);
    }
}

/// A warning-only lookup must not fail after a change was already committed.
#[tokio::test]
async fn warning_lookup_failure_leaves_refuse_unchanged_and_allow_skips_it() {
    let (_upstream, gateway) = setup().await;
    let (key, _) = gateway.store.create_key("a", None).await.unwrap();
    let damage = "ALTER TABLE projects DROP COLUMN uncounted_since";
    gateway.db.execute(damage, damage).await;
    let target = format!("/keys/{}/uncounted", key.id);
    let (status, _) = admin(&gateway, "PUT", &target, r#"{"uncounted":"refuse"}"#).await;
    assert_eq!(status, 500);
    assert!(
        gateway.store.key_listing().await.unwrap()[0]
            .uncounted_since
            .is_none()
    );
    let (status, body) = admin(&gateway, "PUT", &target, r#"{"uncounted":"allow"}"#).await;
    assert_eq!(status, 200, "{body}");
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// AC-14: each change leaves one log line, with its scope, the value and who
/// asked.
#[tokio::test]
async fn each_setting_is_logged_once() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a"]).await;
    ok(&gateway, &["project", "create", "app"]).await;
    let lines = |word: &str| -> Vec<String> {
        let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        text.lines()
            .filter(|line| line.contains(word))
            .map(String::from)
            .collect()
    };

    for (target, body) in [
        ("/keys/1/uncounted", r#"{"uncounted":"refuse"}"#),
        ("/projects/app/uncounted", r#"{"uncounted":"refuse"}"#),
        ("/keys/1/uncounted", r#"{"uncounted":"allow"}"#),
    ] {
        let (status, reply) = admin(&gateway, "PUT", target, body).await;
        assert_eq!(status, 200, "{target}: {reply}");
    }

    let keys = lines("key uncounted set");
    assert_eq!(keys.len(), 2, "{keys:#?}");
    assert!(keys[0].contains("key_id=1"), "{}", keys[0]);
    assert!(keys[0].contains("refuse=true"), "{}", keys[0]);
    assert!(keys[0].ends_with("by=\"cli\""), "{}", keys[0]);
    assert!(keys[1].contains("refuse=false"), "{}", keys[1]);
    let projects = lines("project uncounted set");
    assert_eq!(projects.len(), 1, "{projects:#?}");
    assert!(projects[0].contains("project_id=2"), "{}", projects[0]);
    assert!(projects[0].contains("refuse=true"), "{}", projects[0]);
    assert!(projects[0].ends_with("by=\"cli\""), "{}", projects[0]);
}
