//! The ceilings a gateway key carries.

mod common;

use std::time::Duration;

use common::{Canned, FakeUpstream, TestGateway, raw_send};
use rusqlite::Connection;
use serde_json::{Value, json};
use torii::limits::parse_rule;

/// The gateway clock starts on Friday 2027-01-15 at 08:00 UTC.
const TO_MIDNIGHT: u64 = 16 * 3600;
const TO_MONDAY: u64 = TO_MIDNIGHT + 2 * 86_400;
const TO_FEBRUARY: u64 = TO_MIDNIGHT + 16 * 86_400;

const MESSAGES: &str = "/p/prov/v1/messages";

/// Ten tokens; 10 USD at the price below.
const WITH_USAGE: &str = r#"{"model":"claude-x","usage":{"input_tokens":4,"output_tokens":6}}"#;

struct Reply {
    status: u16,
    retry_after: Option<u64>,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn message(&self) -> String {
        self.json()["error"]["message"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

async fn setup() -> (FakeUpstream, TestGateway) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n\
         [providers.prov.prices]\n\
         claude-x = {{ input = 1000000.0, output = 1000000.0 }}\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-marker");
    (upstream, gateway)
}

/// A new key carrying these rules.
fn limited(gateway: &TestGateway, label: &str, rules: &[&str]) -> String {
    let (key, plain) = gateway.store.create_key(label, None).unwrap();
    let rules: Vec<_> = rules.iter().map(|r| parse_rule(r).unwrap()).collect();
    assert!(gateway.store.set_key_limits(key.id, &rules).unwrap());
    plain
}

async fn post(gateway: &TestGateway, key: &str, path: &str) -> Reply {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let reply = client
        .post(gateway.url(path))
        .header("x-api-key", key)
        .body("{}")
        .send()
        .await
        .unwrap();
    let status = reply.status().as_u16();
    let retry_after = reply
        .headers()
        .get("retry-after")
        .map(|value| value.to_str().unwrap().parse().unwrap());
    Reply {
        status,
        retry_after,
        body: reply.bytes().await.unwrap().to_vec(),
    }
}

async fn status(gateway: &TestGateway, key: &str) -> u16 {
    post(gateway, key, MESSAGES).await.status
}

fn answers(upstream: &FakeUpstream, body: &str, times: usize) {
    for _ in 0..times {
        upstream.enqueue(Canned::new(200, &[], vec![body.as_bytes().to_vec()]));
    }
}

fn ledger_rows(gateway: &TestGateway) -> i64 {
    Connection::open(gateway.home.path().join("gateway.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM ledger", [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn request_ceiling_refuses_the_next_request() {
    let (upstream, gateway) = setup().await;
    let key = limited(&gateway, "a", &["day:requests=2"]);
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(status(&gateway, &key).await, 200);

    let third = post(&gateway, &key, MESSAGES).await;

    assert_eq!(third.status, 429);
    assert_eq!(third.retry_after, Some(TO_MIDNIGHT));
    let message = "gateway key limit reached: day requests 2";
    let expected = json!({
        "type": "error",
        "error": {"type": "gateway_limit_exceeded", "message": message},
    });
    assert_eq!(third.json(), expected);
    let chat = post(&gateway, &key, "/p/prov/v1/chat/completions").await;
    let expected = json!({"error": {
        "message": message,
        "type": "gateway_limit_exceeded",
        "code": "gateway_limit_exceeded",
    }});
    assert_eq!(chat.status, 429);
    assert_eq!(chat.json(), expected);
    assert_eq!(upstream.seen().len(), 2);
    assert_eq!(ledger_rows(&gateway), 2);
}

#[tokio::test]
async fn token_and_cost_ceilings_use_the_ledger() {
    let (upstream, gateway) = setup().await;
    answers(&upstream, WITH_USAGE, 4);
    for (rule, message) in [
        ("day:tokens=20", "day tokens 20"),
        ("month:cost=20", "month cost 20"),
    ] {
        let key = limited(&gateway, rule, &[rule]);
        assert_eq!(status(&gateway, &key).await, 200, "{rule}");
        assert_eq!(status(&gateway, &key).await, 200, "{rule}");

        let refused = post(&gateway, &key, MESSAGES).await;

        assert_eq!(refused.status, 429, "{rule}");
        let expected = format!("gateway key limit reached: {message}");
        assert_eq!(refused.message(), expected);
    }
    assert_eq!(upstream.seen().len(), 4);
}

#[tokio::test]
async fn window_rolls_over() {
    let (upstream, gateway) = setup().await;
    let key = limited(&gateway, "a", &["day:requests=1"]);
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(status(&gateway, &key).await, 429);

    let almost = Duration::from_secs(TO_MIDNIGHT) - Duration::from_millis(1500);
    gateway.clock.advance(almost);
    let late = post(&gateway, &key, MESSAGES).await;
    assert_eq!((late.status, late.retry_after), (429, Some(2)));
    gateway.clock.advance(Duration::from_millis(1400));
    let last = post(&gateway, &key, MESSAGES).await;
    assert_eq!((last.status, last.retry_after), (429, Some(1)));

    gateway.clock.advance(Duration::from_millis(100));
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(upstream.seen().len(), 2);
}

#[tokio::test]
async fn retry_after_runs_to_the_end_of_the_longest_window_reached() {
    let (_upstream, gateway) = setup().await;
    for (label, rules, wait, window) in [
        ("w", vec!["week:requests=1"], TO_MONDAY, "week"),
        ("m", vec!["month:requests=1"], TO_FEBRUARY, "month"),
        (
            "all",
            vec!["day:requests=1", "month:requests=1", "week:requests=1"],
            TO_FEBRUARY,
            "month",
        ),
    ] {
        let key = limited(&gateway, label, &rules);
        assert_eq!(status(&gateway, &key).await, 200, "{label}");

        let refused = post(&gateway, &key, MESSAGES).await;

        assert_eq!(refused.retry_after, Some(wait), "{label}");
        let expected = format!("gateway key limit reached: {window} requests 1");
        assert_eq!(refused.message(), expected);
    }
}

#[tokio::test]
async fn unknown_usage_counts_for_requests_but_not_tokens() {
    let (upstream, gateway) = setup().await;
    let key = limited(&gateway, "a", &["day:requests=2", "day:tokens=1"]);
    answers(&upstream, "{}", 2);
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(status(&gateway, &key).await, 200);

    let third = post(&gateway, &key, MESSAGES).await;

    assert_eq!(third.message(), "gateway key limit reached: day requests 2");
}

#[tokio::test]
async fn limits_of_one_key_do_not_affect_another() {
    let (_upstream, gateway) = setup().await;
    let first = limited(&gateway, "a", &["day:requests=1"]);
    let second = limited(&gateway, "b", &["day:requests=1"]);
    let free = gateway.key("free");
    assert_eq!(status(&gateway, &first).await, 200);
    assert_eq!(status(&gateway, &first).await, 429);

    assert_eq!(status(&gateway, &second).await, 200);
    for _ in 0..3 {
        assert_eq!(status(&gateway, &free).await, 200);
    }
}

#[tokio::test]
async fn a_limit_is_checked_after_the_request_and_before_its_body() {
    let (upstream, gateway) = setup().await;
    let key = limited(&gateway, "a", &["day:requests=1"]);
    assert_eq!(status(&gateway, &key).await, 200);
    let auth = ("x-api-key", key.as_str());

    let (traced, _) = raw_send(&gateway.base, "TRACE", MESSAGES, &[auth]).await;
    let queried = format!("{MESSAGES}?k=torii_x");
    let (query, _) = raw_send(&gateway.base, "POST", &queried, &[auth]).await;
    // The body is announced and never sent, so waiting for it would hang.
    let announced = [auth, ("content-length", "1000")];
    let unsent = raw_send(&gateway.base, "POST", MESSAGES, &announced);
    let (early, _) = tokio::time::timeout(Duration::from_secs(2), unsent)
        .await
        .expect("the body was awaited");

    assert_eq!((traced, query, early), (405, 400, 429));
    assert_eq!(upstream.seen().len(), 1);
}

#[tokio::test]
async fn an_unreadable_stored_limit_refuses_the_request() {
    let (upstream, gateway) = setup().await;
    let key = limited(&gateway, "a", &["day:requests=5"]);
    Connection::open(gateway.home.path().join("gateway.db"))
        .unwrap()
        .execute("UPDATE gateway_keys SET limits = 'garbage'", [])
        .unwrap();

    let reply = post(&gateway, &key, MESSAGES).await;

    assert_eq!(reply.status, 500);
    assert_eq!(reply.json()["error"]["type"], "gateway_internal");
    assert!(upstream.seen().is_empty());
    assert_eq!(ledger_rows(&gateway), 0);
}
