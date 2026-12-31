//! `torii account test`: one request with an account's own secret.

use std::time::Duration;

use serde_json::{Value, json};
use torii::store::GroupBy;

use super::common::{Canned, FakeUpstream, TestGateway};
use super::support::*;

/// A provider `prov` that can be tested, with these settings besides, and its
/// account 1.
async fn testable(more: &str) -> (FakeUpstream, TestGateway) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}/api\"\ntest_path = \"v1/models\"\n{more}",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "main", "sk-marker").await;
    (upstream, gateway)
}

async fn test(gateway: &TestGateway) -> Ran {
    run_in(gateway.home.path(), &["account", "test", "1"], b"").await
}

async fn state_of(gateway: &TestGateway) -> String {
    let list = ok(gateway, &["account", "list"]).await.stdout;
    row(&list, "main")[3].clone()
}

/// Has the account rest, as a request that met a spent quota does.
async fn rest(upstream: &FakeUpstream, gateway: &TestGateway) {
    let key = gateway.key("caller").await;
    answer(upstream, 429, "{}");
    assert_eq!(proxy(gateway, &key, "prov").await, 429);
    assert_eq!(state_of(gateway).await, "cooling");
}

#[tokio::test]
async fn a_good_secret_works_and_ends_the_rest() {
    let (upstream, gateway) = testable("").await;
    rest(&upstream, &gateway).await;
    answer(&upstream, 200, "zz-reply");

    let ran = test(&gateway).await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let says = "account 1 works: the provider answered 200 in ";
    assert!(ran.stdout.starts_with(says), "{}", ran.stdout);
    assert_eq!(state_of(&gateway).await, "active");
    let seen = upstream.seen().pop().unwrap();
    assert_eq!(
        (seen.method.as_str(), seen.path_and_query.as_str()),
        ("GET", "/api/v1/models")
    );
    assert_eq!(seen.values("authorization"), ["Bearer sk-marker"]);
    assert!(seen.body.is_empty());
    for text in [&ran.stdout, &ran.stderr] {
        assert!(!text.contains("sk-marker") && !text.contains("zz-reply"));
    }
}

#[tokio::test]
async fn a_bad_answer_is_said_and_changes_nothing() {
    let (upstream, gateway) = testable("").await;
    let cases = [
        (401, "refused"),
        (403, "refused"),
        (402, "out of quota"),
        (429, "out of quota"),
        (404, "unexpected answer"),
        (500, "unexpected answer"),
    ];

    for (status, says) in cases {
        answer(&upstream, status, "zz-reply");
        let ran = test(&gateway).await;

        assert_eq!(ran.code, Some(1), "{status}");
        assert_eq!(ran.stdout, "", "{status}");
        assert!(ran.stderr.contains(says), "{status}: {}", ran.stderr);
        assert!(ran.stderr.contains(&status.to_string()), "{}", ran.stderr);
        assert!(!ran.stderr.contains("zz-reply"), "{}", ran.stderr);
        assert_eq!(state_of(&gateway).await, "active", "{status}");
    }
    rest(&upstream, &gateway).await;
    answer(&upstream, 401, "");
    test(&gateway).await;
    assert_eq!(state_of(&gateway).await, "cooling");
}

/// The secret would go to where the provider sends it.
#[tokio::test]
async fn a_redirect_is_not_followed() {
    let (upstream, gateway) = testable("").await;
    let elsewhere = FakeUpstream::start().await;
    let to = format!("http://{}/", elsewhere.addr);
    upstream.enqueue(Canned::new(302, &[("location", &to)], vec![]));

    let ran = test(&gateway).await;

    assert_eq!(ran.code, Some(1));
    assert!(ran.stderr.contains("unexpected answer"), "{}", ran.stderr);
    assert!(!ran.stderr.contains(&to), "{}", ran.stderr);
    assert!(elsewhere.seen().is_empty());
}

#[tokio::test]
async fn a_provider_that_does_not_answer_is_not_reached() {
    let (upstream, silent) = testable("idle_timeout_secs = 1\n").await;
    let late = Canned::new(200, &[], vec![]);
    upstream.enqueue_stalled(late, Duration::from_secs(20));
    let gone = TestGateway::start(
        "[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\ntest_path = \"models\"\n",
    )
    .await;
    gone.account("prov", "main", "sk-marker").await;

    for gateway in [&silent, &gone] {
        let ran = test(gateway).await;

        assert_eq!(ran.code, Some(1));
        assert!(ran.stderr.contains("not reached"), "{}", ran.stderr);
        assert!(!ran.stderr.contains("127.0.0.1"), "{}", ran.stderr);
        assert_eq!(state_of(gateway).await, "active");
    }
}

/// Only the status is wanted.
#[tokio::test]
async fn a_reply_without_an_end_is_not_waited_for() {
    let (upstream, gateway) = testable("").await;
    upstream.enqueue_hanging(Canned::new(200, &[], vec![b"x".to_vec()]));

    let ran = tokio::time::timeout(Duration::from_secs(8), test(&gateway)).await;

    assert_eq!(ran.expect("it waited").code, Some(0));
}

#[tokio::test]
async fn a_disabled_account_can_be_tested_and_stays_disabled() {
    let (upstream, gateway) = testable("").await;
    ok(&gateway, &["account", "disable", "1"]).await;
    answer(&upstream, 200, "");

    assert_eq!(test(&gateway).await.code, Some(0));

    assert_eq!(state_of(&gateway).await, "disabled");
}

#[tokio::test]
async fn what_cannot_be_tested_is_said_and_nothing_is_sent() {
    let (upstream, gateway) = setup().await;
    gateway.account("prov", "main", "sk-marker").await;
    gateway.account("gone", "main", "sk-marker").await;
    let sign_in = "INSERT INTO accounts (provider, name, kind, secret, position)
        VALUES ('openai-codex', 'main', 'chatgpt', ";
    let (file, server) = (
        format!("{sign_in}x'01', 0)"),
        format!("{sign_in}'\\x01', 0)"),
    );
    gateway.db.execute(&file, &server).await;
    let cases = [
        ("1", "`test_path`"),
        ("2", "not configured"),
        ("3", "ChatGPT"),
        ("99", "no such account"),
    ];

    for (id, says) in cases {
        let ran = run_in(gateway.home.path(), &["account", "test", id], b"").await;

        assert_eq!(ran.code, Some(1), "{id}");
        assert!(ran.stderr.contains(says), "{id}: {}", ran.stderr);
    }
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn the_credential_goes_where_the_provider_takes_it() {
    let cases = [
        ("auth = \"bearer\"\n", "authorization", "Bearer sk-marker"),
        ("auth = \"x-api-key\"\n", "x-api-key", "sk-marker"),
        ("auth = \"header:x-own\"\n", "x-own", "sk-marker"),
        // There is no caller whose header it could follow.
        ("wire = \"anthropic-messages\"\n", "x-api-key", "sk-marker"),
    ];
    for (more, header, value) in cases {
        let (upstream, gateway) = testable(&format!("{more}user_agent = \"own/1\"\n")).await;

        assert_eq!(test(&gateway).await.code, Some(0), "{more}");

        let seen = upstream.seen().pop().unwrap();
        assert_eq!(seen.values(header), [value], "{more}");
        assert_eq!(seen.values("user-agent"), ["own/1"], "{more}");
        // Without it that API refuses whatever the key is.
        let version = seen.values("anthropic-version").len();
        assert_eq!(version, usize::from(header == "x-api-key"), "{more}");
    }
}

#[tokio::test]
async fn no_row_is_written_to_the_ledger() {
    let (upstream, gateway) = testable("").await;

    assert_eq!(test(&gateway).await.code, Some(0));
    assert_eq!(upstream.seen().len(), 1);

    let since = std::time::UNIX_EPOCH;
    let used = gateway.store.report(GroupBy::Provider, since).await;
    assert_eq!(used.unwrap(), []);
}

#[tokio::test]
async fn the_route_names_what_came_of_it() {
    let (upstream, gateway) = testable("").await;
    answer(&upstream, 429, "");

    let (status, body) = admin(&gateway, "POST", "/accounts/1/test", "").await;

    let mut body: Value = serde_json::from_str(&body).unwrap();
    assert!(body["latency_ms"].take().is_u64(), "{body}");
    let expected = json!({
        "status": 429, "latency_ms": null, "verdict": "out_of_quota",
        "sent_in": "authorization", "mirrored": true,
    });
    assert_eq!((status, body), (200, expected));
}

/// With `mirror` a good secret in the wrong header would else look bad.
#[tokio::test]
async fn a_refusal_names_the_header_that_the_secret_was_sent_in() {
    for (more, header) in [
        ("", "authorization"),
        ("auth = \"x-api-key\"\n", "x-api-key"),
    ] {
        let (upstream, gateway) = testable(more).await;
        answer(&upstream, 401, "");

        let said = test(&gateway).await.stderr;

        let expected = format!("its secret, sent in `{header}`, was refused");
        assert!(said.contains(&expected), "{said}");
        // Only there is it torii that chose the header.
        assert_eq!(said.contains("set `auth`"), more.is_empty(), "{said}");
    }
}

/// Any answer would read as a good secret.
#[tokio::test]
async fn an_account_whose_secret_is_never_sent_is_not_tested() {
    let (upstream, gateway) = testable("auth = \"none\"\n").await;

    let ran = test(&gateway).await;

    assert_eq!(ran.code, Some(1));
    assert!(ran.stderr.contains("no secret is sent"), "{}", ran.stderr);
    assert!(upstream.seen().is_empty());
}

/// A secret pasted where the id belongs.
#[tokio::test]
async fn what_is_no_id_is_not_repeated() {
    let (_upstream, gateway) = setup().await;

    let args = ["account", "test", "sk-marker"];
    let ran = run_in(gateway.home.path(), &args, b"").await;

    assert_eq!(ran.code, Some(2));
    assert!(ran.stderr.contains("torii account test <id>"));
    assert!(!ran.stderr.contains("marker"), "{}", ran.stderr);
}
