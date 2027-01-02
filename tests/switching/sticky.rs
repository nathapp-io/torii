//! A conversation stays on the account that last answered it.

use std::time::Duration;

use axum::http::HeaderValue;
use torii::admin::client::Client;

use crate::common::{Canned, FakeUpstream, TestGateway};
use crate::{account, client, reply, secrets, setup};

const HEADERS: [&str; 7] = [
    "x-opencode-session",
    "x-session-affinity",
    "x-session-id",
    "session_id",
    "x-claude-code-session-id",
    "session-id",
    "x-client-request-id",
];
const HOUR: Duration = Duration::from_secs(3600);
/// Longer than the first rest after a quota reply.
const RESTED: Duration = Duration::from_secs(301);

/// Sends one request with `headers` and returns its status.
async fn send(gateway: &TestGateway, key: &str, headers: &[(&str, &[u8])]) -> u16 {
    let mut request = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", key)
        .body("{}");
    for (name, value) in headers {
        request = request.header(*name, HeaderValue::from_bytes(value).unwrap());
    }
    request.send().await.unwrap().status().as_u16()
}

async fn session(gateway: &TestGateway, key: &str, id: &str) -> u16 {
    send(gateway, key, &[("x-session-id", id.as_bytes())]).await
}

/// The secret used by one successful request with `headers`.
async fn used(
    upstream: &FakeUpstream,
    gateway: &TestGateway,
    key: &str,
    headers: &[(&str, &[u8])],
) -> String {
    let before = upstream.seen().len();
    assert_eq!(send(gateway, key, headers).await, 200);
    let sent = secrets(upstream);
    assert_eq!(sent.len(), before + 1);
    sent[before].clone()
}

/// Leaves the session in `headers` bound to `two`, with `one` recovered.
async fn bind_to_two(
    upstream: &FakeUpstream,
    gateway: &TestGateway,
    key: &str,
    headers: &[(&str, &[u8])],
) {
    upstream.enqueue(reply(429));
    assert_eq!(send(gateway, key, headers).await, 200);
    assert_eq!(secrets(upstream).last().unwrap(), "sk-two");
    gateway.clock.advance(RESTED);
}

/// The live sessions of each account, as `GET /status` reports them.
async fn bound(gateway: &TestGateway) -> Vec<u64> {
    let admin = Client::connect_to(&gateway.home.path().join("admin.sock")).unwrap();
    let rows: Vec<serde_json::Value> = admin.get("/status").await.unwrap();
    rows.iter()
        .map(|row| row["sessions"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn session_stays_on_the_account_that_answered_after_the_preferred_one_recovers() {
    let (upstream, gateway, key) = setup().await;
    bind_to_two(&upstream, &gateway, &key, &[("x-session-id", b"S")]).await;
    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);

    let same = used(&upstream, &gateway, &key, &[("x-session-id", b"S")]).await;
    let other = used(&upstream, &gateway, &key, &[("x-session-id", b"T")]).await;
    let none = used(&upstream, &gateway, &key, &[]).await;

    assert_eq!(
        (same, other, none),
        ("sk-two".into(), "sk-one".into(), "sk-one".into())
    );
}

#[tokio::test]
async fn session_moves_when_its_account_is_resting_or_disabled() {
    let (upstream, gateway, key) = setup().await;
    let s: &[(&str, &[u8])] = &[("x-session-id", b"S")];
    assert_eq!(used(&upstream, &gateway, &key, s).await, "sk-one");

    // A request of no session sends `one` to rest.
    upstream.enqueue(reply(429));
    assert_eq!(send(&gateway, &key, &[]).await, 200);
    assert_eq!(used(&upstream, &gateway, &key, s).await, "sk-two");
    // The write that names `one` may still be under way, and until it has ended
    // `bound` gives `one`, which the clock is about to bring back.
    assert!(
        gateway.pool.settled(Duration::from_secs(10)).await,
        "the binding was not written"
    );
    gateway.clock.advance(RESTED);
    assert_eq!(used(&upstream, &gateway, &key, s).await, "sk-two");

    let two = account(&gateway, "two").await.id;
    gateway
        .store
        .set_account_enabled(two, false, None)
        .await
        .unwrap();
    assert_eq!(used(&upstream, &gateway, &key, s).await, "sk-one");
    // That reply binds the conversation to `one` in the background, and until
    // the write has ended `bound` gives the account still being written.
    assert!(
        gateway.pool.settled(Duration::from_secs(10)).await,
        "the binding was not written"
    );
    gateway
        .store
        .set_account_enabled(two, true, None)
        .await
        .unwrap();
    assert_eq!(used(&upstream, &gateway, &key, s).await, "sk-one");
}

#[tokio::test]
async fn a_reply_that_is_not_ok_neither_binds_nor_unbinds() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(reply(400));
    assert_eq!(session(&gateway, &key, "S").await, 400);
    assert_eq!(bound(&gateway).await, [0, 0]);

    bind_to_two(&upstream, &gateway, &key, &[("x-session-id", b"S")]).await;
    upstream.enqueue(reply(400));
    assert_eq!(session(&gateway, &key, "S").await, 400);

    assert_eq!(bound(&gateway).await, [0, 1]);
    assert_eq!(secrets(&upstream).last().unwrap(), "sk-two");
}

#[tokio::test]
async fn binding_expires_after_an_hour_idle() {
    let (upstream, gateway, key) = setup().await;
    let s: &[(&str, &[u8])] = &[("x-session-id", b"S")];
    bind_to_two(&upstream, &gateway, &key, s).await;

    // Each use starts the hour again.
    for _ in 0..2 {
        gateway
            .clock
            .advance(HOUR - RESTED - Duration::from_secs(1));
        assert_eq!(used(&upstream, &gateway, &key, s).await, "sk-two");
        gateway.clock.advance(RESTED);
    }
    gateway.clock.advance(HOUR - RESTED);

    assert_eq!(bound(&gateway).await, [0, 0]);
    assert_eq!(used(&upstream, &gateway, &key, s).await, "sk-one");
}

#[tokio::test]
async fn each_recognised_session_header_binds() {
    for name in HEADERS {
        let (upstream, gateway, key) = setup().await;
        let headers: &[(&str, &[u8])] = &[(name, b"S")];
        bind_to_two(&upstream, &gateway, &key, headers).await;

        let next = used(&upstream, &gateway, &key, headers).await;

        assert_eq!(next, "sk-two", "{name}");
    }
}

#[tokio::test]
async fn header_priority_order() {
    let (upstream, gateway, key) = setup().await;
    bind_to_two(&upstream, &gateway, &key, &[("x-session-id", b"S")]).await;

    for (index, pair) in HEADERS.windows(2).enumerate() {
        let (high, low) = (pair[0], pair[1]);
        let other = format!("other-{index}");
        let first: &[(&str, &[u8])] = &[(low, other.as_bytes()), (high, b"S")];
        let second: &[(&str, &[u8])] = &[(high, other.as_bytes()), (low, b"S")];
        let empty: &[(&str, &[u8])] = &[(high, b""), (low, b"S")];

        assert_eq!(
            used(&upstream, &gateway, &key, first).await,
            "sk-two",
            "{high}"
        );
        assert_eq!(
            used(&upstream, &gateway, &key, second).await,
            "sk-one",
            "{low}"
        );
        assert_eq!(
            used(&upstream, &gateway, &key, empty).await,
            "sk-two",
            "{high}"
        );
    }
}

#[tokio::test]
async fn overlong_or_non_ascii_session_values_are_ignored() {
    let (_upstream, gateway, key) = setup().await;
    let long = [b'a'; 257];
    let ignored: [&[u8]; 4] = [&long, b"caf\xc3\xa9", b"two words", b"tab\there"];
    for value in ignored {
        // A lower header does not stand in for the one that was chosen.
        let headers: &[(&str, &[u8])] = &[("x-session-id", value), ("session_id", b"S")];
        assert_eq!(send(&gateway, &key, headers).await, 200);
    }
    assert_eq!(bound(&gateway).await, [0, 0]);

    let longest = [b'a'; 256];
    let headers: &[(&str, &[u8])] = &[("x-session-id", &longest)];
    assert_eq!(send(&gateway, &key, headers).await, 200);
    assert_eq!(bound(&gateway).await, [1, 0]);
}

#[tokio::test]
async fn session_headers_are_forwarded_unchanged() {
    let (upstream, gateway, key) = setup().await;
    let sent = HEADERS.map(|name| (name, format!("Value-of:{name}/1")));
    let headers = sent
        .each_ref()
        .map(|(name, value)| (*name, value.as_bytes()));

    assert_eq!(send(&gateway, &key, &headers).await, 200);

    let seen = upstream.seen();
    for (name, value) in &sent {
        assert_eq!(seen[0].values(name), [value.as_str()], "{name}");
    }
}

#[tokio::test]
async fn status_shows_bound_session_counts() {
    let (upstream, gateway, key) = setup().await;
    assert_eq!(bound(&gateway).await, [0, 0]);

    bind_to_two(&upstream, &gateway, &key, &[("x-session-id", b"S")]).await;
    for id in ["T", "U", "U"] {
        assert_eq!(session(&gateway, &key, id).await, 200);
    }
    upstream.enqueue(Canned::new(200, &[], vec![]));
    assert_eq!(session(&gateway, &key, "S").await, 200);

    assert_eq!(bound(&gateway).await, [2, 1]);
}
