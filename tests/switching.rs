#[path = "switching/body.rs"]
mod body;
mod common;
#[path = "switching/credentials.rs"]
mod credentials;
#[path = "switching/resend.rs"]
mod resend;
#[path = "switching/sticky.rs"]
mod sticky;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Canned, FakeUpstream, TestGateway};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use torii::store::Account;

pub(crate) fn toml(address: impl std::fmt::Display, extra: &str) -> String {
    format!("[providers.prov]\nbase_url = \"http://{address}/v1\"\n{extra}")
}

/// A gateway with accounts `one` and `two` on the provider at `address`.
pub(crate) async fn gateway_to(address: impl std::fmt::Display) -> (TestGateway, String) {
    with_two_accounts(&toml(address, "")).await
}

async fn with_two_accounts(providers: &str) -> (TestGateway, String) {
    let gateway = TestGateway::start(providers).await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    (gateway, key)
}

pub(crate) async fn setup() -> (FakeUpstream, TestGateway, String) {
    setup_with("").await
}

/// `setup` with more provider configuration.
pub(crate) async fn setup_with(extra: &str) -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let (gateway, key) = with_two_accounts(&toml(upstream.addr, extra)).await;
    (upstream, gateway, key)
}

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

pub(crate) async fn call(gateway: &TestGateway, key: &str) -> reqwest::Response {
    client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", key)
        .body("{\"n\":  1}")
        .send()
        .await
        .unwrap()
}

pub(crate) async fn status(gateway: &TestGateway, key: &str) -> u16 {
    call(gateway, key).await.status().as_u16()
}

/// The account secrets the upstream was sent, in order.
pub(crate) fn secrets(upstream: &FakeUpstream) -> Vec<String> {
    upstream
        .seen()
        .iter()
        .map(|seen| seen.values("x-api-key").join(","))
        .collect()
}

pub(crate) fn reply(status: u16) -> Canned {
    Canned::new(status, &[], vec![])
}

pub(crate) async fn account(gateway: &TestGateway, name: &str) -> Account {
    gateway
        .store
        .list_accounts(None)
        .await
        .unwrap()
        .into_iter()
        .find(|account| account.name == name)
        .unwrap()
}

fn seconds(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[tokio::test]
async fn stays_on_first_account_across_requests() {
    let (upstream, gateway, key) = setup().await;

    for _ in 0..3 {
        assert_eq!(status(&gateway, &key).await, 200);
    }

    assert_eq!(secrets(&upstream), ["sk-one"; 3]);
}

#[tokio::test]
async fn moves_on_429_and_caller_sees_success() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(reply(429));
    upstream.enqueue(Canned::new(200, &[], vec![b"ok".to_vec()]));

    let first = call(&gateway, &key).await;

    assert_eq!(first.status(), 200);
    assert_eq!(first.text().await.unwrap(), "ok");
    let seen = upstream.seen();
    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
    assert_eq!(seen[0].body, b"{\"n\":  1}");
    assert_eq!(seen[1].body, seen[0].body);
    assert_eq!(seen[1].values("content-length"), ["9"]);

    gateway.clock.advance(seconds(299));
    status(&gateway, &key).await;
    gateway.clock.advance(seconds(1));
    status(&gateway, &key).await;

    assert_eq!(secrets(&upstream)[2..], ["sk-two", "sk-one"]);
}

#[tokio::test]
async fn retry_after_from_the_upstream_sets_the_cooldown() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(429, &[("retry-after", "7")], vec![]));
    status(&gateway, &key).await;

    gateway.clock.advance(seconds(6));
    status(&gateway, &key).await;
    gateway.clock.advance(seconds(1));
    status(&gateway, &key).await;

    assert_eq!(secrets(&upstream)[2..], ["sk-two", "sk-one"]);
}

/// An upstream that answers each connection with the next status in `script`,
/// or hangs up without a reply where the script has `None`.
async fn hanging_upstream(script: &'static [Option<u16>]) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let served = Arc::new(AtomicUsize::new(0));
    let count = served.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let index = count.fetch_add(1, Ordering::SeqCst);
            let mut request = Vec::new();
            let mut part = [0; 1024];
            while !request.ends_with(b"{\"n\":  1}") {
                let read = stream.read(&mut part).await.unwrap();
                assert!(read > 0, "the gateway stopped sending");
                request.extend_from_slice(&part[..read]);
            }
            if let Some(status) = script.get(index).copied().flatten() {
                let text = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                stream.write_all(text.as_bytes()).await.unwrap();
            }
        }
    });
    (address, served)
}

#[tokio::test]
async fn moves_on_402_and_5xx() {
    for failure in [402, 500, 503] {
        let (upstream, gateway, key) = setup().await;
        // Too long to wait for, so the account is not tried again.
        upstream.enqueue(Canned::new(failure, &[("retry-after", "60")], vec![]));

        assert_eq!(status(&gateway, &key).await, 200, "{failure}");
        // `one` is cooling, so the next request goes to `two` alone.
        assert_eq!(status(&gateway, &key).await, 200, "{failure}");
        assert_eq!(
            secrets(&upstream),
            ["sk-one", "sk-two", "sk-two"],
            "{failure}"
        );
    }
}

#[tokio::test]
async fn silence_before_the_headers_cools_the_account() {
    let (upstream, gateway, key) = setup_with("idle_timeout_secs = 1").await;
    upstream.enqueue_stalled(reply(200), seconds(30));

    assert_eq!(status(&gateway, &key).await, 502);
    assert_eq!(status(&gateway, &key).await, 200);

    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
}

#[tokio::test]
async fn a_reply_is_returned_when_a_later_account_gets_none() {
    let (address, served) = hanging_upstream(&[Some(500), Some(500), Some(500), None]).await;
    let (gateway, key) = gateway_to(address).await;

    assert_eq!(status(&gateway, &key).await, 500);
    assert_eq!(served.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn no_reply_from_any_account_is_502() {
    let (gateway, key) = gateway_to("127.0.0.1:1").await;

    let first = call(&gateway, &key).await;

    assert_eq!(first.status(), 502);
    // Nothing was sent, so the caller may try again.
    assert!(!first.headers().contains_key("x-should-retry"));
    let body = first.text().await.unwrap();
    assert!(body.contains("gateway_upstream_unavailable"), "{body}");
    // Both are now resting, and are tried all the same.
    assert_eq!(status(&gateway, &key).await, 502);
}

#[tokio::test]
async fn returns_last_upstream_reply_when_all_fail() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(429, &[("x-n", "first")], vec![b"a".to_vec()]));
    upstream.enqueue(Canned::new(429, &[("x-n", "second")], vec![b"b".to_vec()]));

    let got = call(&gateway, &key).await;

    assert_eq!(got.status(), 429);
    assert_eq!(got.headers()["x-n"], "second");
    assert_eq!(got.text().await.unwrap(), "b");
    assert_eq!(upstream.seen().len(), 2);
}

#[tokio::test]
async fn does_not_retry_other_4xx() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(reply(400));

    assert_eq!(status(&gateway, &key).await, 400);
    assert_eq!(status(&gateway, &key).await, 200);

    assert_eq!(secrets(&upstream), ["sk-one", "sk-one"]);
}

#[tokio::test]
async fn no_retry_after_first_byte() {
    let (upstream, gateway, key) = setup().await;
    let partial = Canned::new(200, &[], vec![b"partial".to_vec()]);
    upstream.enqueue_truncated(partial.delayed(Duration::from_millis(200)));

    let mut got = call(&gateway, &key).await;

    assert_eq!(got.status(), 200);
    assert_eq!(got.chunk().await.unwrap().unwrap(), "partial");
    assert!(got.chunk().await.is_err());
    assert_eq!(upstream.seen().len(), 1);
}

#[tokio::test]
async fn concurrent_requests_on_a_429_both_fail_over_once() {
    let (upstream, gateway, key) = setup().await;
    // Held back until both requests have been sent with `sk-one`.
    for _ in 0..2 {
        upstream.enqueue_stalled(reply(429), Duration::from_millis(500));
    }

    let both = tokio::join!(status(&gateway, &key), status(&gateway, &key));

    assert_eq!(both, (200, 200));
    assert_eq!(secrets(&upstream), ["sk-one", "sk-one", "sk-two", "sk-two"]);
    gateway.clock.advance(seconds(299));
    status(&gateway, &key).await;
    gateway.clock.advance(seconds(1));
    status(&gateway, &key).await;
    assert_eq!(secrets(&upstream)[4..], ["sk-two", "sk-one"]);
}

#[tokio::test]
async fn all_accounts_resting_still_tries_them_soonest_first_and_returns_the_provider_reply() {
    let (upstream, gateway, key) = setup().await;
    // `one` rests for 100 seconds and `two` for 50, so `two` is the sooner.
    upstream.enqueue(Canned::new(429, &[("retry-after", "100")], vec![]));
    upstream.enqueue(Canned::new(429, &[("retry-after", "50")], vec![]));
    assert_eq!(status(&gateway, &key).await, 429);
    upstream.enqueue(Canned::new(429, &[("x-n", "two")], vec![]));
    upstream.enqueue(Canned::new(429, &[("x-n", "one")], vec![b"real".to_vec()]));

    let got = call(&gateway, &key).await;

    assert_eq!(got.status(), 429);
    assert_eq!(got.headers()["x-n"], "one");
    assert_eq!(got.text().await.unwrap(), "real");
    assert_eq!(secrets(&upstream)[2..], ["sk-two", "sk-one"]);
}

#[tokio::test]
async fn single_account_provider_always_reaches_upstream_while_resting() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    upstream.enqueue(reply(429));
    assert_eq!(status(&gateway, &key).await, 429);
    let id = account(&gateway, "one").await.id;
    assert!(gateway.pool.cooling_until(id).is_some());

    assert_eq!(status(&gateway, &key).await, 200);

    assert_eq!(secrets(&upstream), ["sk-one", "sk-one"]);
    // The success ended the rest.
    assert_eq!(gateway.pool.cooling_until(id), None);
}

#[tokio::test]
async fn all_accounts_disabled_is_503_no_account() {
    let (upstream, gateway, key) = setup().await;
    for name in ["one", "two"] {
        let id = account(&gateway, name).await.id;
        gateway
            .store
            .set_account_enabled(id, false, None)
            .await
            .unwrap();
    }

    let got = call(&gateway, &key).await;

    assert_eq!(got.status(), 503);
    assert!(got.text().await.unwrap().contains("gateway_no_account"));
    assert!(upstream.seen().is_empty());
}
