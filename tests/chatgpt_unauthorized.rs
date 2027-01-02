//! A 401 on a `chatgpt` account and the one retry that may follow.

mod common;
#[path = "chatgpt_unauthorized/regressions.rs"]
mod regressions;

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Canned, FakeUpstream, TestGateway};
use futures_util::future::join_all;
use serde_json::{Value, json};
use torii::attempts::Came;
use tower::ServiceExt;

const PATH: &str = "/p/codex/backend-api/codex/responses";
const LIMIT: Duration = Duration::from_secs(30);
const ELEVEN: Duration = Duration::from_secs(11 * 60);

fn jwt(marker: &str) -> String {
    let claims = format!(
        r#"{{"https://api.openai.com/auth":{{"chatgpt_account_id":"acct-1"}},"m":"{marker}"}}"#
    );
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims))
}

fn reply(status: u16, body: Value) -> Canned {
    Canned::new(status, &[], vec![body.to_string().into_bytes()])
}

fn renewed(access: &str, refresh: &str) -> Canned {
    reply(
        200,
        json!({"access_token": access, "refresh_token": refresh, "expires_in": 3600}),
    )
}

fn unauthorized() -> Canned {
    reply(401, json!({"error": "revoked"}))
}

fn ok() -> Canned {
    reply(200, json!({"ok": true}))
}

fn config(issuer: &FakeUpstream, upstream: &FakeUpstream) -> String {
    format!(
        "[chatgpt]\nclient_id = \"test-client\"\nissuer = \"http://{}\"\n\
         [providers.codex]\nbase_url = \"http://{}\"\nauth = \"chatgpt\"\n",
        issuer.addr, upstream.addr
    )
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn call(gateway: &TestGateway, method: &str, path: &str, body: Value) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let app = torii::admin::build_admin_app(gateway.gateway.clone());
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, 200, "{body}");
    body
}

/// A sign-in of the account `name`; returns its access token.
async fn sign_in(
    gateway: &TestGateway,
    issuer: &FakeUpstream,
    name: &str,
    marker: &str,
    life: i64,
) -> String {
    let token = jwt(marker);
    issuer.enqueue(reply(
        200,
        json!({"device_auth_id": "d", "user_code": "ABCD-EFGH", "interval": "0"}),
    ));
    issuer.enqueue(reply(
        200,
        json!({"authorization_code": "code", "code_verifier": "v"}),
    ));
    issuer.enqueue(reply(
        200,
        json!({"access_token": token, "refresh_token": format!("r-{marker}"), "expires_in": life}),
    ));
    let made = call(
        gateway,
        "POST",
        "/logins",
        json!({"provider": "codex", "name": name}),
    )
    .await;
    let path = format!("/logins/{}/poll", made["id"].as_str().unwrap());
    call(gateway, "POST", &path, json!({})).await;
    token
}

struct Setup {
    issuer: FakeUpstream,
    upstream: FakeUpstream,
    gateway: TestGateway,
    key: String,
}

async fn setup() -> Setup {
    let issuer = FakeUpstream::start().await;
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&config(&issuer, &upstream)).await;
    let key = gateway.key("caller").await;
    Setup {
        issuer,
        upstream,
        gateway,
        key,
    }
}

fn spawn_send(gateway: &TestGateway, key: &str) -> tokio::task::JoinHandle<u16> {
    let request = client().post(gateway.url(PATH)).bearer_auth(key).body("{}");
    tokio::spawn(async move { request.send().await.unwrap().status().as_u16() })
}

async fn send(gateway: &TestGateway, key: &str) -> u16 {
    spawn_send(gateway, key).await.unwrap()
}

fn bearers(upstream: &FakeUpstream) -> Vec<String> {
    let seen = upstream.seen();
    seen.iter()
        .map(|seen| seen.values("authorization").join(","))
        .collect()
}

fn refreshes(issuer: &FakeUpstream) -> usize {
    let seen = issuer.seen();
    let bodies = seen
        .iter()
        .map(|seen| String::from_utf8_lossy(&seen.body).into_owned());
    bodies
        .filter(|body| body.contains("grant_type=refresh_token"))
        .count()
}

async fn until_seen(upstream: &FakeUpstream, count: usize) {
    let deadline = Instant::now() + LIMIT;
    while upstream.seen().len() < count {
        assert!(Instant::now() < deadline, "too little was seen");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// What `torii account list` shows: the state of the account `name`.
async fn state_of(gateway: &TestGateway, name: &str) -> String {
    let list = call(gateway, "GET", "/accounts", json!({})).await;
    let all = list.as_array().or(list["accounts"].as_array()).unwrap();
    let found = all.iter().find(|a| a["name"] == name).unwrap();
    found["state"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_401_on_old_tokens_refreshes_once_and_sends_again() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    let new = jwt("new");
    s.issuer.enqueue(renewed(&new, "r-new"));
    s.upstream.enqueue(unauthorized());
    s.upstream.enqueue(ok());

    // AC-1
    assert_eq!(send(&s.gateway, &s.key).await, 200);

    assert_eq!(refreshes(&s.issuer), 1);
    let seen = bearers(&s.upstream);
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1], format!("Bearer {new}"));
    let attempts = &s.gateway.state.attempts;
    let counted = attempts
        .since(&s.gateway.store, std::time::UNIX_EPOCH)
        .await;
    let came: Vec<_> = counted.unwrap().iter().map(|one| one.came).collect();
    assert_eq!(came, [Came::Ok, Came::Refused]);
}

/// The further tries take the new tokens, as the old ones are refused.
#[tokio::test]
async fn a_server_error_after_the_refresh_is_tried_again_with_the_new_tokens() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    let new = jwt("new");
    s.issuer.enqueue(renewed(&new, "r-new"));
    s.upstream.enqueue(unauthorized());
    s.upstream.enqueue(reply(503, json!({})));
    s.upstream.enqueue(ok());

    assert_eq!(send(&s.gateway, &s.key).await, 200);

    assert_eq!(refreshes(&s.issuer), 1);
    let seen = bearers(&s.upstream);
    assert_eq!(seen.len(), 3);
    assert_eq!(
        seen[1..],
        [format!("Bearer {new}"), format!("Bearer {new}")]
    );
}

#[tokio::test]
async fn ten_requests_that_get_a_401_share_one_refresh() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    let new = jwt("new");
    s.issuer.enqueue(renewed(&new, "r-new"));
    let releases: Vec<_> = (0..10)
        .map(|_| s.upstream.enqueue_held(unauthorized()))
        .collect();
    for _ in 0..10 {
        s.upstream.enqueue(ok());
    }
    let sent: Vec<_> = (0..10).map(|_| spawn_send(&s.gateway, &s.key)).collect();
    until_seen(&s.upstream, 10).await;
    for release in releases {
        release.send(()).unwrap();
    }

    // AC-2
    let statuses = join_all(sent).await;
    assert!(statuses.into_iter().all(|status| status.unwrap() == 200));
    assert_eq!(refreshes(&s.issuer), 1);
    let seen = bearers(&s.upstream);
    assert_eq!(seen.len(), 20);
    assert!(seen[10..].iter().all(|b| *b == format!("Bearer {new}")));
    assert_eq!(state_of(&s.gateway, "one").await, "active");
}

#[tokio::test]
async fn a_401_joins_the_refresh_another_request_started() {
    let s = setup().await;
    // 1000 s: after 11 minutes 5 minutes 40 seconds are left, so they are used.
    sign_in(&s.gateway, &s.issuer, "one", "old", 1000).await;
    s.gateway.clock.advance(ELEVEN);
    let held = s.upstream.enqueue_held(unauthorized());
    let first = spawn_send(&s.gateway, &s.key);
    until_seen(&s.upstream, 1).await;
    // Now 4 minutes are left, which the second request refreshes.
    s.gateway.clock.advance(Duration::from_secs(100));
    let new = jwt("new");
    let at = s.issuer.seen().len();
    let release = s.issuer.enqueue_held(renewed(&new, "r-new"));
    s.upstream.enqueue(ok());
    s.upstream.enqueue(ok());
    let second = spawn_send(&s.gateway, &s.key);
    until_seen(&s.issuer, at + 1).await;
    held.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    release.send(()).unwrap();

    // AC-3
    assert_eq!(first.await.unwrap(), 200);
    assert_eq!(second.await.unwrap(), 200);
    assert_eq!(refreshes(&s.issuer), 1);
    let seen = bearers(&s.upstream);
    assert_eq!(seen.len(), 3);
    assert!(seen[1..].iter().all(|b| *b == format!("Bearer {new}")));
}

#[tokio::test]
async fn a_401_stands_after_a_reload_moved_the_provider() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    let held = s.upstream.enqueue_held(unauthorized());
    let sent = spawn_send(&s.gateway, &s.key);
    until_seen(&s.upstream, 1).await;
    let elsewhere = FakeUpstream::start().await;
    common::ui::reload(&s.gateway, &config(&s.issuer, &elsewhere)).await;
    let signed = sign_in(&s.gateway, &s.issuer, "one", "signed", 3600).await;
    held.send(()).unwrap();

    // AC-4
    assert_eq!(sent.await.unwrap(), 401);
    assert_eq!(s.upstream.seen().len(), 1);
    assert!(!bearers(&s.upstream).contains(&format!("Bearer {signed}")));
    assert!(elsewhere.seen().is_empty());
    assert_eq!(refreshes(&s.issuer), 0);
}

#[tokio::test]
async fn a_401_on_recent_tokens_makes_no_refresh() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(Duration::from_secs(9 * 60));
    s.upstream.enqueue(unauthorized());

    // AC-5
    assert_eq!(send(&s.gateway, &s.key).await, 401);

    assert_eq!(refreshes(&s.issuer), 0);
    assert_eq!(s.upstream.seen().len(), 1);
}

#[tokio::test]
async fn a_401_on_tokens_replaced_since_they_were_read_sends_the_stored_ones() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    let held = s.upstream.enqueue_held(unauthorized());
    s.upstream.enqueue(ok());
    let sent = spawn_send(&s.gateway, &s.key);
    until_seen(&s.upstream, 1).await;
    let signed = sign_in(&s.gateway, &s.issuer, "one", "signed", 3600).await;
    held.send(()).unwrap();

    // AC-6
    assert_eq!(sent.await.unwrap(), 200);
    assert_eq!(refreshes(&s.issuer), 0);
    let seen = bearers(&s.upstream);
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1], format!("Bearer {signed}"));
}

#[tokio::test]
async fn a_retry_that_got_200_leaves_the_account_active_also_as_one_of_two() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    sign_in(&s.gateway, &s.issuer, "two", "second", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    s.issuer.enqueue(renewed(&jwt("new"), "r-new"));
    s.upstream.enqueue(unauthorized());
    s.upstream.enqueue(ok());

    // AC-7
    assert_eq!(send(&s.gateway, &s.key).await, 200);

    assert_eq!(state_of(&s.gateway, "one").await, "active");
    assert_eq!(state_of(&s.gateway, "two").await, "active");
    assert_eq!(s.upstream.seen().len(), 2);
}

#[tokio::test]
async fn a_401_whose_refresh_ended_disables_the_account() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    s.issuer
        .enqueue(reply(400, json!({"error": "invalid_grant"})));
    s.upstream.enqueue(unauthorized());

    // AC-8
    assert_eq!(send(&s.gateway, &s.key).await, 401);

    assert_eq!(state_of(&s.gateway, "one").await, "disabled");
    assert_eq!(s.upstream.seen().len(), 1);
}

#[tokio::test]
async fn a_401_whose_refresh_failed_for_now_stands_and_the_account_stays_active() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    s.issuer.enqueue(reply(503, json!({})));
    s.upstream.enqueue(unauthorized());

    // AC-9
    assert_eq!(send(&s.gateway, &s.key).await, 401);

    assert_eq!(refreshes(&s.issuer), 1);
    assert_eq!(s.upstream.seen().len(), 1);
    assert_eq!(state_of(&s.gateway, "one").await, "active");
}

#[tokio::test]
async fn a_second_401_goes_to_the_caller() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    s.issuer.enqueue(renewed(&jwt("new"), "r-new"));
    s.upstream.enqueue(unauthorized());
    s.upstream.enqueue(unauthorized());

    // AC-10
    assert_eq!(send(&s.gateway, &s.key).await, 401);

    assert_eq!(refreshes(&s.issuer), 1);
    assert_eq!(s.upstream.seen().len(), 2);
}

#[tokio::test]
async fn a_401_for_a_body_over_32_mb_makes_no_refresh() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(ELEVEN);
    s.upstream.enqueue(unauthorized());
    let body = vec![b'a'; 33_554_433];

    // AC-11
    let status = client()
        .post(s.gateway.url(PATH))
        .bearer_auth(&s.key)
        .body(body)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();

    assert_eq!(status, 401);
    assert_eq!(refreshes(&s.issuer), 0);
    assert_eq!(s.upstream.seen().len(), 1);
}
