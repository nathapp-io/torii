//! `torii account delete`, and the admin route behind it.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tracing::subscriber::NoSubscriber;

use super::common::{Canned, FakeUpstream, TestGateway};
use super::support::*;

/// Sends one proxied request and reads the whole reply.
async fn call(gateway: &TestGateway, key: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", key)
        .body("{}");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let reply = request.send().await.unwrap();
    let status = reply.status().as_u16();
    (status, reply.text().await.unwrap())
}

/// Waits until the upstream has been sent `count` requests.
async fn until_sent(upstream: &FakeUpstream, count: usize) {
    let sent = async {
        while upstream.seen().len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), sent)
        .await
        .expect("nothing was sent");
}

#[tokio::test]
async fn delete_of_an_enabled_account_exits_zero() {
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;

    let ran = run_in(gateway.home.path(), &["account", "delete", "1"], b"").await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
}

#[tokio::test]
async fn delete_of_an_enabled_account_prints_nothing() {
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;

    let ran = run_in(gateway.home.path(), &["account", "delete", "1"], b"").await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert_eq!(ran.stderr, "");
}

#[tokio::test]
async fn a_deleted_account_is_no_longer_listed() {
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    add_account(&gateway, "prov", "two", "sk-two").await;

    ok(&gateway, &["account", "delete", "1"]).await;
    let list = ok(&gateway, &["account", "list"]).await.stdout;

    let names: Vec<&str> = list
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2))
        .collect();
    assert!(!names.contains(&"one"), "{list}");
    assert!(names.contains(&"two"), "{list}");
}

#[tokio::test]
async fn deleting_an_unknown_account_exits_one() {
    let (_upstream, gateway) = setup().await;

    let ran = run_in(gateway.home.path(), &["account", "delete", "99"], b"").await;

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("no such account"), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
}

#[tokio::test]
async fn a_secret_typed_in_place_of_an_id_is_not_repeated() {
    let (_upstream, gateway) = setup().await;

    let ran = run_in(
        gateway.home.path(),
        &["account", "delete", "sk-marker"],
        b"",
    )
    .await;

    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(!ran.stdout.contains("sk-marker"), "{}", ran.stdout);
    assert!(!ran.stderr.contains("sk-marker"), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("usage: torii account delete <id>"),
        "{}",
        ran.stderr
    );
}

#[tokio::test]
async fn an_extra_argument_is_not_repeated() {
    let (_upstream, gateway) = setup().await;

    let ran = run_in(
        gateway.home.path(),
        &["account", "delete", "1", "sk-marker"],
        b"",
    )
    .await;

    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(!ran.stdout.contains("sk-marker"), "{}", ran.stdout);
    assert!(!ran.stderr.contains("sk-marker"), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("usage: torii account delete <id>"),
        "{}",
        ran.stderr
    );
}

#[tokio::test]
async fn delete_help_says_what_it_does() {
    let (_upstream, gateway) = setup().await;

    let ran = run_in(gateway.home.path(), &["account", "delete", "--help"], b"").await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stdout.contains("Delete an account for good"),
        "{}",
        ran.stdout
    );
}

#[tokio::test]
async fn deleting_an_id_that_is_not_a_number_is_not_found() {
    let (_upstream, gateway) = setup().await;

    let (status, body) = admin(&gateway, "DELETE", "/accounts/x", "").await;

    assert_eq!(status, 404);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["error"], "no such account");
}

#[tokio::test]
async fn an_account_of_a_provider_no_longer_configured_is_deleted() {
    let (_upstream, gateway) = setup().await;
    gateway.account("gone", "one", "sk-one").await;

    let (status, body) = admin(&gateway, "DELETE", "/accounts/1", "").await;

    assert_eq!(status, 200, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body, json!({}));
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_next_request_uses_the_other_accounts_secret() {
    let (upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    add_account(&gateway, "prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    answer(&upstream, 200, WITH_USAGE);
    assert_eq!(proxy(&gateway, &key, "prov").await, 200);
    assert_eq!(secrets(&upstream), ["sk-one"]);

    let (status, _) = admin(&gateway, "DELETE", "/accounts/1", "").await;
    assert_eq!(status, 200);
    answer(&upstream, 200, WITH_USAGE);
    assert_eq!(proxy(&gateway, &key, "prov").await, 200);

    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
}

#[tokio::test]
async fn deleting_the_only_account_leaves_the_provider_without_one() {
    let (upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;

    let (status, _) = admin(&gateway, "DELETE", "/accounts/1", "").await;
    assert_eq!(status, 200);
    let (status, body) = call(&gateway, &key, &[]).await;

    assert_eq!(status, 503);
    assert!(
        body.contains("no account is available for this provider"),
        "{body}"
    );
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn a_conversation_bound_to_a_deleted_account_moves_to_another() {
    let (upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    add_account(&gateway, "prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    answer(&upstream, 200, WITH_USAGE);
    let (first, _) = call(&gateway, &key, &[("x-session-id", "S")]).await;
    assert_eq!(first, 200);
    assert_eq!(secrets(&upstream), ["sk-one"]);

    let (status, _) = admin(&gateway, "DELETE", "/accounts/1", "").await;
    assert_eq!(status, 200);
    answer(&upstream, 200, WITH_USAGE);
    let (next, _) = call(&gateway, &key, &[("x-session-id", "S")]).await;

    assert_eq!(next, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
}

#[tokio::test]
async fn a_request_already_at_the_provider_still_gets_its_reply() {
    let (upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    let body = b"{\"reply\":\"from-provider\"}".to_vec();
    let release = upstream.enqueue_held(Canned::new(200, &[], vec![body]));

    let served = call(&gateway, &key, &[]);
    let delete = async {
        until_sent(&upstream, 1).await;
        let (status, _) = admin(&gateway, "DELETE", "/accounts/1", "").await;
        assert_eq!(status, 200);
        release.send(()).unwrap();
    };
    let ((status, reply), ()) = tokio::join!(served, delete);

    assert_eq!(status, 200);
    assert!(reply.contains("from-provider"), "{reply}");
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

impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[tokio::test]
async fn deleting_an_account_is_logged_once() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // test's thread could be cached as disabled; a second one prevents that.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;

    let (status, _) = admin(&gateway, "DELETE", "/accounts/1", "").await;

    assert_eq!(status, 200);
    let lines: Vec<String> = captured
        .text()
        .lines()
        .filter(|line| line.contains("account deleted"))
        .map(String::from)
        .collect();
    assert_eq!(lines.len(), 1, "{lines:#?}");
    assert!(
        lines[0].ends_with(": account deleted account_id=1 by=\"cli\""),
        "{}",
        lines[0]
    );
}
