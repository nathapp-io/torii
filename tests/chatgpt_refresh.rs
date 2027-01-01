//! Refreshing a sign-in's tokens before they end: one refresh at a time per
//! account, also across instances, and what is stored wins.

mod common;
#[path = "chatgpt_refresh/persistence.rs"]
mod persistence;
#[path = "chatgpt_refresh/regressions.rs"]
mod regressions;
#[path = "chatgpt_refresh/stopping.rs"]
mod stopping;
#[path = "chatgpt_refresh/stuck.rs"]
mod stuck;

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Canned, FakeUpstream, TestGateway};
use futures_util::future::join_all;
use serde_json::{Value, json};
use torii::chatgpt::tokens::ChatGptTokens;
use torii::secret::MasterKey;
use tower::ServiceExt;

const PATH: &str = "/p/codex/backend-api/codex/responses";
/// Past any tokens a sign-in of these tests gets.
const EXPIRED: Duration = Duration::from_secs(3600);
const LIMIT: Duration = Duration::from_secs(30);

pub fn jwt(marker: &str) -> String {
    let claims = format!(
        r#"{{"https://api.openai.com/auth":{{"chatgpt_account_id":"acct-1"}},"m":"{marker}"}}"#
    );
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims))
}

pub fn reply(status: u16, body: Value) -> Canned {
    Canned::new(status, &[], vec![body.to_string().into_bytes()])
}

/// The issuer's answer to a refresh.
pub fn renewed(access: &str, refresh: &str) -> Canned {
    reply(
        200,
        json!({"access_token": access, "refresh_token": refresh, "expires_in": 3600}),
    )
}

fn config(issuer: &FakeUpstream, upstream: &FakeUpstream) -> String {
    format!(
        "[chatgpt]\nclient_id = \"test-client\"\nissuer = \"http://{}\"\n\
         [providers.codex]\nbase_url = \"http://{}\"\nauth = \"chatgpt\"\n",
        issuer.addr, upstream.addr
    )
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn post(gateway: &TestGateway, path: &str, body: Value) -> Value {
    let request = Request::post(path)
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

/// A sign-in of the account `one` whose tokens live `life` seconds from the
/// gateway's clock; returns its access token.
async fn sign_in(gateway: &TestGateway, issuer: &FakeUpstream, marker: &str, life: i64) -> String {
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
    let made = post(
        gateway,
        "/logins",
        json!({"provider": "codex", "name": "one"}),
    )
    .await;
    let path = format!("/logins/{}/poll", made["id"].as_str().unwrap());
    post(gateway, &path, json!({})).await;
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

async fn send(gateway: &TestGateway, key: &str) -> u16 {
    let request = client()
        .post(gateway.url(PATH))
        .header("authorization", format!("Bearer {key}"))
        .body("{}");
    request.send().await.unwrap().status().as_u16()
}

/// `send`, in a task of its own.
fn spawn_send(gateway: &TestGateway, key: &str) -> tokio::task::JoinHandle<u16> {
    let request = client()
        .post(gateway.url(PATH))
        .header("authorization", format!("Bearer {key}"))
        .body("{}");
    tokio::spawn(async move { request.send().await.unwrap().status().as_u16() })
}

/// The `authorization` values the provider was sent, in order.
fn bearers(upstream: &FakeUpstream) -> Vec<String> {
    let seen = upstream.seen();
    seen.iter()
        .map(|seen| seen.values("authorization").join(","))
        .collect()
}

async fn account_id(gateway: &TestGateway) -> i64 {
    gateway.store.list_accounts(None).await.unwrap()[0].id
}

/// The stored tokens of the account, opened; `None` without a secret.
async fn stored(gateway: &TestGateway) -> Option<ChatGptTokens> {
    let master = MasterKey::load(&gateway.home.path().join("master.key")).unwrap();
    let sealed = gateway
        .store
        .account_secret(account_id(gateway).await)
        .await
        .unwrap();
    if sealed.is_empty() {
        return None;
    }
    ChatGptTokens::from_json(&master.open(&sealed).unwrap())
}

/// Waits until the issuer has received `count` requests.
pub async fn until_seen(issuer: &FakeUpstream, count: usize) {
    let deadline = Instant::now() + LIMIT;
    while issuer.seen().len() < count {
        assert!(Instant::now() < deadline, "the issuer saw too little");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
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

#[tokio::test]
async fn tokens_with_six_minutes_left_are_used_as_they_are() {
    let s = setup().await;
    let token = sign_in(&s.gateway, &s.issuer, "old", 360).await;
    let before = s.issuer.seen().len();

    assert_eq!(send(&s.gateway, &s.key).await, 200);

    assert_eq!(bearers(&s.upstream), [format!("Bearer {token}")]);
    assert_eq!(s.issuer.seen().len(), before);
}

#[tokio::test]
async fn tokens_with_four_minutes_left_are_refreshed_first_and_stored() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 240).await;
    let new = jwt("new");
    s.issuer.enqueue(renewed(&new, "r-new"));

    // AC-2
    assert_eq!(send(&s.gateway, &s.key).await, 200);
    assert_eq!(bearers(&s.upstream), [format!("Bearer {new}")]);
    assert_eq!(refreshes(&s.issuer), 1);
    let refresh = s.issuer.seen().last().unwrap().clone();
    assert!(String::from_utf8_lossy(&refresh.body).contains("refresh_token=r-old"));

    // AC-3
    let tokens = stored(&s.gateway).await.unwrap();
    assert_eq!(tokens.access_token, new);
    assert_eq!(tokens.refresh_token, "r-new");
    let restarted = s.gateway.restart().await;
    assert_eq!(send(&restarted, &s.key).await, 200);
    assert_eq!(bearers(&s.upstream)[1], format!("Bearer {new}"));
    assert_eq!(refreshes(&s.issuer), 1);
}

#[tokio::test]
async fn ten_requests_at_once_on_expired_tokens_share_one_refresh() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let new = jwt("new");
    let release = s.issuer.enqueue_held(renewed(&new, "r-new"));
    let before = s.issuer.seen().len();

    let sent: Vec<_> = (0..10).map(|_| spawn_send(&s.gateway, &s.key)).collect();
    until_seen(&s.issuer, before + 1).await;
    // Time for the others to join it.
    tokio::time::sleep(Duration::from_millis(200)).await;
    release.send(()).unwrap();

    for status in join_all(sent).await {
        assert_eq!(status.unwrap(), 200);
    }
    assert_eq!(bearers(&s.upstream), vec![format!("Bearer {new}"); 10]);
    assert_eq!(refreshes(&s.issuer), 1);
}

#[tokio::test]
async fn two_gateways_on_one_database_send_one_refresh_between_them() {
    let s = setup().await;
    if !s.gateway.db.is_postgres() {
        return;
    }
    let b = s.gateway.second(&config(&s.issuer, &s.upstream)).await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    b.clock.advance(EXPIRED);
    let new = jwt("new");
    let release = s.issuer.enqueue_held(renewed(&new, "r-new"));
    let before = s.issuer.seen().len();

    let (one, two) = (spawn_send(&s.gateway, &s.key), spawn_send(&b, &s.key));
    until_seen(&s.issuer, before + 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    release.send(()).unwrap();

    assert_eq!((one.await.unwrap(), two.await.unwrap()), (200, 200));
    assert_eq!(bearers(&s.upstream), vec![format!("Bearer {new}"); 2]);
    assert_eq!(refreshes(&s.issuer), 1);
}

#[tokio::test]
async fn a_claim_that_is_never_ended_is_taken_once_it_has_run_out() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let now = s.gateway.clock_millis();
    let id = account_id(&s.gateway).await;
    assert!(
        s.gateway
            .store
            .claim_refresh(id, "stranger", now, now + 90_000)
            .await
            .unwrap()
    );
    let new = jwt("new");
    s.issuer.enqueue(renewed(&new, "r-new"));
    let before = s.issuer.seen().len();

    let gateway_url = s.gateway.url(PATH);
    let key = s.key.clone();
    let sent = tokio::spawn(async move {
        let request = client().post(gateway_url).bearer_auth(key).body("{}");
        request.send().await.unwrap().status().as_u16()
    });
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        s.issuer.seen().len(),
        before,
        "refreshed under another's claim"
    );
    s.gateway.clock.advance(Duration::from_secs(91));

    assert_eq!(sent.await.unwrap(), 200);
    assert_eq!(bearers(&s.upstream), [format!("Bearer {new}")]);
    assert_eq!(refreshes(&s.issuer), 1);
}

#[tokio::test]
async fn a_caller_who_leaves_does_not_end_the_refresh() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let new = jwt("new");
    let release = s.issuer.enqueue_held(renewed(&new, "r-new"));
    let before = s.issuer.seen().len();

    let request = client()
        .post(s.gateway.url(PATH))
        .bearer_auth(&s.key)
        .body("{}");
    let left = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::select! {
            _ = request.send() => panic!("answered before the issuer"),
            () = until_seen(&s.issuer, before + 1) => {}
        }
    });
    left.await.unwrap();
    release.send(()).unwrap();

    let deadline = Instant::now() + LIMIT;
    while stored(&s.gateway).await.unwrap().access_token != new {
        assert!(Instant::now() < deadline, "the new tokens were not stored");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(stored(&s.gateway).await.unwrap().refresh_token, "r-new");
}

#[tokio::test]
async fn a_sign_in_stored_during_a_refresh_stays_and_is_used() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let release = s
        .issuer
        .enqueue_held(renewed(&jwt("refreshed"), "r-refreshed"));
    let before = s.issuer.seen().len();
    let sent = tokio::spawn({
        let request = client()
            .post(s.gateway.url(PATH))
            .bearer_auth(&s.key)
            .body("{}");
        async move { request.send().await.unwrap().status().as_u16() }
    });
    until_seen(&s.issuer, before + 1).await;

    let signed = sign_in(&s.gateway, &s.issuer, "signed", 3600).await;
    release.send(()).unwrap();

    assert_eq!(sent.await.unwrap(), 200);
    assert_eq!(bearers(&s.upstream), [format!("Bearer {signed}")]);
    let tokens = stored(&s.gateway).await.unwrap();
    assert_eq!(tokens.access_token, signed);
    assert_eq!(tokens.refresh_token, "r-signed");
}

#[tokio::test]
async fn after_a_refresh_that_failed_another_holder_can_claim() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    s.issuer.enqueue(reply(503, json!({})));

    send(&s.gateway, &s.key).await;

    assert_eq!(refreshes(&s.issuer), 1);
    let now = s.gateway.clock_millis();
    let id = account_id(&s.gateway).await;
    assert!(
        s.gateway
            .store
            .claim_refresh(id, "other", now, now + 90_000)
            .await
            .unwrap()
    );
}

trait ClockMillis {
    fn clock_millis(&self) -> i64;
}

impl ClockMillis for TestGateway {
    fn clock_millis(&self) -> i64 {
        use torii::clock::Clock;
        let now = self
            .clock
            .now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        now.as_millis() as i64
    }
}
