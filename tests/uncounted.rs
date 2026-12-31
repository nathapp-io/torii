//! The requests of a key that has a request it could not count.

mod common;

use std::time::Duration;

use common::{Canned, FakeUpstream, TestGateway};
use serde_json::Value;
use torii::clock::Clock;
use torii::limits::parse_rule;

/// The gateway clock starts on Friday 2027-01-15 at 08:00 UTC.
const TO_MIDNIGHT: u64 = 16 * 3600;

const MESSAGES: &str = "/p/prov/v1/messages";
const SPEECH: &str = "/p/prov/v1/audio/speech";

/// Ten tokens of a model that has no price: the cost stays unknown.
const UNPRICED_USAGE: &str = r#"{"model":"unpriced","usage":{"input_tokens":4,"output_tokens":6}}"#;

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

/// A gateway with one provider, no prices, and one account.
async fn setup() -> (FakeUpstream, TestGateway) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-marker").await;
    (upstream, gateway)
}

/// A new key in the default project carrying these rules.
async fn key_with(gateway: &TestGateway, label: &str, rules: &[&str]) -> (i64, String) {
    let rules: Vec<_> = rules.iter().map(|text| parse_rule(text).unwrap()).collect();
    let (key, plain) = gateway.store.create_key(label, None).await.unwrap();
    assert!(gateway.store.set_key_limits(key.id, &rules).await.unwrap());
    (key.id, plain)
}

/// A new key in `project` carrying these rules.
async fn key_in(
    gateway: &TestGateway,
    project: &str,
    label: &str,
    rules: &[&str],
) -> (i64, String) {
    let rules: Vec<_> = rules.iter().map(|text| parse_rule(text).unwrap()).collect();
    let (key, plain) = gateway
        .store
        .create_key_in(project, label, None, &rules)
        .await
        .unwrap();
    (key.id, plain)
}

/// Sets the key to stop on uncounted requests from this moment on.
async fn stop_key(gateway: &TestGateway, id: i64) {
    let since = gateway.clock.now();
    assert!(
        gateway
            .store
            .set_key_uncounted(id, Some(since))
            .await
            .unwrap()
    );
}

/// Sets the project to stop its keys on uncounted requests from this moment on.
async fn stop_project(gateway: &TestGateway, name: &str) {
    let since = gateway.clock.now();
    gateway
        .store
        .set_project_uncounted(name, Some(since))
        .await
        .unwrap();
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

fn answers(upstream: &FakeUpstream, body: &str, times: usize) {
    for _ in 0..times {
        upstream.enqueue(Canned::new(200, &[], vec![body.as_bytes().to_vec()]));
    }
}

async fn ledger_rows(gateway: &TestGateway) -> i64 {
    assert!(gateway.store.flush(Duration::from_secs(10)).await);
    let count = gateway.db.rows("SELECT COUNT(*) FROM ledger").await;
    count[0][0].int().unwrap()
}

/// A reset ignores requests that arrived earlier, even if still uploading.
#[tokio::test]
async fn resetting_refuse_during_a_buffered_upload_does_not_restop_the_key() {
    use axum::body::{Body, to_bytes};
    use axum::extract::ConnectInfo;
    use axum::http::Request;
    use tower::ServiceExt;

    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "{}", 2);
    let (reading, read) = tokio::sync::oneshot::channel();
    let (resume, resumed) = tokio::sync::oneshot::channel();
    let body = Body::from_stream(futures_util::stream::once(async move {
        reading.send(()).unwrap();
        resumed.await.unwrap();
        Ok::<_, std::io::Error>("{}")
    }));
    let request = Request::post(MESSAGES)
        .header("x-api-key", &key)
        .header("content-length", "2")
        .extension(ConnectInfo(
            "127.0.0.1:1234".parse::<std::net::SocketAddr>().unwrap(),
        ))
        .body(body)
        .unwrap();
    let app = gateway.app.clone();
    let upload = tokio::spawn(async move {
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        to_bytes(response.into_body(), usize::MAX).await.unwrap();
    });
    read.await.unwrap(); // Admission finished and the buffered body is being read.
    gateway.clock.advance(Duration::from_secs(1));
    stop_key(&gateway, id).await;
    resume.send(()).unwrap();
    upload.await.unwrap();
    assert_eq!(post(&gateway, &key, MESSAGES).await.status, 200);
}

/// AC-1: a speech request answered 200 is uncounted, so the next is refused.
#[tokio::test]
async fn a_key_with_a_token_rule_gets_429_after_an_uncounted_speech_request() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "ID3", 1);

    let first = post(&gateway, &key, SPEECH).await;
    let refused = post(&gateway, &key, SPEECH).await;

    assert_eq!(first.status, 200);
    assert_eq!(refused.status, 429);
    assert_eq!(refused.json()["error"]["type"], "gateway_limit_exceeded");
}

/// AC-2: the refusal names the key and the rule that stopped it.
#[tokio::test]
async fn the_refusal_of_a_stopped_key_names_the_key_and_the_rule() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "ID3", 1);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 200);

    let refused = post(&gateway, &key, SPEECH).await;

    let message =
        "gateway key stopped: a request could not be counted toward its limit day tokens 1000";
    assert_eq!(refused.message(), message);
}

/// AC-3: the caller waits until the rule's window ends.
#[tokio::test]
async fn the_refusal_of_a_stopped_key_retries_after_the_end_of_the_rule_window() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "ID3", 1);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 200);

    let refused = post(&gateway, &key, SPEECH).await;

    assert_eq!(
        (refused.status, refused.retry_after),
        (429, Some(TO_MIDNIGHT))
    );
}

/// AC-4: tokens of a model without a price leave the cost unknown, which stops
/// a cost rule.
#[tokio::test]
async fn a_cost_rule_is_stopped_by_a_reply_whose_model_has_no_price() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:cost=5"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, UNPRICED_USAGE, 1);

    let first = post(&gateway, &key, MESSAGES).await;
    let refused = post(&gateway, &key, MESSAGES).await;

    assert_eq!(first.status, 200);
    assert_eq!(refused.status, 429);
    let message = "gateway key stopped: a request could not be counted toward its limit day cost 5";
    assert_eq!(refused.message(), message);
}

/// AC-5: without the setting an uncounted request stops nothing.
#[tokio::test]
async fn a_token_rule_with_no_setting_gets_200_after_a_reply_without_usage() {
    let (upstream, gateway) = setup().await;
    let (_id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    let found = gateway.store.find_key(&key).await.unwrap().unwrap();
    assert_eq!(found.uncounted_since, None);
    answers(&upstream, "{}", 2);

    let first = post(&gateway, &key, MESSAGES).await;
    let second = post(&gateway, &key, MESSAGES).await;

    assert_eq!((first.status, second.status), (200, 200));
}

/// AC-6: a key's own setting does not reach the rules of its project.
#[tokio::test]
async fn a_key_with_a_setting_and_no_rule_is_not_stopped_by_its_projects_rule() {
    let (upstream, gateway) = setup().await;
    let rules = vec![parse_rule("day:tokens=1000").unwrap()];
    gateway
        .store
        .create_project("app", None, &rules)
        .await
        .unwrap();
    let (id, key) = key_in(&gateway, "app", "a", &[]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "{}", 2);

    let first = post(&gateway, &key, MESSAGES).await;
    let second = post(&gateway, &key, MESSAGES).await;

    assert_eq!((first.status, second.status), (200, 200));
}

/// AC-7: an uncounted request of one key stops the other keys of its project.
#[tokio::test]
async fn a_project_setting_stops_its_other_keys() {
    let (upstream, gateway) = setup().await;
    let rules = vec![parse_rule("day:cost=5").unwrap()];
    gateway
        .store
        .create_project("app", None, &rules)
        .await
        .unwrap();
    stop_project(&gateway, "app").await;
    let (_one_id, one) = key_in(&gateway, "app", "one", &[]).await;
    let (_two_id, two) = key_in(&gateway, "app", "two", &[]).await;
    answers(&upstream, UNPRICED_USAGE, 1);

    let first = post(&gateway, &one, MESSAGES).await;
    let refused = post(&gateway, &two, MESSAGES).await;

    assert_eq!(first.status, 200);
    assert_eq!(refused.status, 429);
    let message = "project stopped: a request could not be counted toward its limit day cost 5";
    assert_eq!(refused.message(), message);
}

/// AC-8: the request that was uncounted falls out of the window, so the key
/// goes on.
#[tokio::test]
async fn a_stopped_key_goes_on_once_the_window_ends() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "ID3", 2);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 200);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 429);

    gateway.clock.advance(Duration::from_secs(TO_MIDNIGHT));
    let after = post(&gateway, &key, SPEECH).await;

    assert_eq!(after.status, 200);
}

/// AC-9: setting the time again lets a stopped key go on.
#[tokio::test]
async fn a_stopped_key_goes_on_after_the_setting_is_moved_past_its_request() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "ID3", 2);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 200);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 429);

    gateway.clock.advance(Duration::from_secs(1));
    stop_key(&gateway, id).await;
    let after = post(&gateway, &key, SPEECH).await;

    assert_eq!(after.status, 200);
}

/// AC-10: a reached limit is answered before a stop.
#[tokio::test]
async fn a_reached_limit_keeps_its_message_when_the_key_is_stopped_too() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:requests=1", "day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "ID3", 1);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 200);

    let refused = post(&gateway, &key, SPEECH).await;

    assert_eq!(refused.status, 429);
    assert_eq!(
        refused.message(),
        "gateway key limit reached: day requests 1"
    );
}

/// AC-13: the refused request is not recorded.
#[tokio::test]
async fn a_refused_request_leaves_no_row_in_the_ledger() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "ID3", 1);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 200);

    let refused = post(&gateway, &key, SPEECH).await;

    assert_eq!(refused.status, 429);
    assert_eq!(ledger_rows(&gateway).await, 1);
}

/// AC-14: when both the key and its project are stopped, the longer window is
/// named.
#[tokio::test]
async fn the_longest_window_is_named_when_both_key_and_project_are_stopped() {
    let (upstream, gateway) = setup().await;
    let project_rules = vec![parse_rule("month:tokens=9000").unwrap()];
    gateway
        .store
        .create_project("app", None, &project_rules)
        .await
        .unwrap();
    stop_project(&gateway, "app").await;
    let (id, key) = key_in(&gateway, "app", "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    answers(&upstream, "ID3", 1);
    assert_eq!(post(&gateway, &key, SPEECH).await.status, 200);

    let refused = post(&gateway, &key, SPEECH).await;

    assert_eq!(refused.status, 429);
    let message =
        "project stopped: a request could not be counted toward its limit month tokens 9000";
    assert_eq!(refused.message(), message);
}

/// AC-15: a ledger that cannot be read refuses the request.
#[tokio::test]
async fn when_the_ledger_is_gone_a_set_stopped_key_does_not_reach_the_provider() {
    let (upstream, gateway) = setup().await;
    let (id, key) = key_with(&gateway, "a", &["day:tokens=1000"]).await;
    stop_key(&gateway, id).await;
    gateway
        .db
        .execute("DROP TABLE ledger", "DROP TABLE ledger")
        .await;

    let reply = post(&gateway, &key, SPEECH).await;

    assert_eq!(reply.status, 500);
    assert!(upstream.seen().is_empty());
}
