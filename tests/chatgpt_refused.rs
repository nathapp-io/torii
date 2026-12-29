//! Refreshes that fail: an ended sign-in and an issuer that cannot be reached.

mod common;

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Canned, FakeUpstream, TestGateway};
use serde_json::{Value, json};
use torii::pool::CoolingReason;
use tower::ServiceExt;

const PATH: &str = "/p/codex/backend-api/codex/responses";
const EXPIRED: Duration = Duration::from_secs(3600);
const LIMIT: Duration = Duration::from_secs(30);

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

fn config(issuer: &FakeUpstream, upstream: &FakeUpstream, client_id: bool) -> String {
    let client = if client_id {
        "client_id = \"test-client\"\n"
    } else {
        ""
    };
    format!(
        "[chatgpt]\n{client}issuer = \"http://{}\"\n\
         [providers.codex]\nbase_url = \"http://{}\"\nauth = \"chatgpt\"\n",
        issuer.addr, upstream.addr
    )
}

fn client() -> reqwest::Client {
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
    let made = post(
        gateway,
        "/logins",
        json!({"provider": "codex", "name": name}),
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

async fn setup_with(client_id: bool) -> Setup {
    let issuer = FakeUpstream::start().await;
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&config(&issuer, &upstream, client_id)).await;
    let key = gateway.key("caller").await;
    Setup {
        issuer,
        upstream,
        gateway,
        key,
    }
}

async fn setup() -> Setup {
    setup_with(true).await
}

async fn send(gateway: &TestGateway, key: &str) -> u16 {
    let request = client()
        .post(gateway.url(PATH))
        .header("authorization", format!("Bearer {key}"))
        .body("{}");
    request.send().await.unwrap().status().as_u16()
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

async fn until_seen(issuer: &FakeUpstream, count: usize) {
    let deadline = Instant::now() + LIMIT;
    while issuer.seen().len() < count {
        assert!(Instant::now() < deadline, "the issuer saw too little");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn account(gateway: &TestGateway, name: &str) -> torii::store::Account {
    let all = gateway.store.list_accounts(None).await.unwrap();
    all.into_iter().find(|a| a.name == name).unwrap()
}

fn refused() -> Canned {
    reply(400, json!({"error": "invalid_grant"}))
}

#[tokio::test]
async fn a_refresh_that_ended_disables_the_account_with_a_reason() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    s.issuer.enqueue(refused());

    // AC-1
    assert_eq!(send(&s.gateway, &s.key).await, 503);

    let one = account(&s.gateway, "one").await;
    assert!(!one.enabled);
    let reason = one.disabled_reason.unwrap();
    assert!(reason.contains("torii account login"), "{reason}");
}

#[tokio::test]
async fn a_refresh_that_ended_sends_the_request_to_the_next_account() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    let two = sign_in(&s.gateway, &s.issuer, "two", "second", 7200).await;
    s.gateway.clock.advance(EXPIRED);
    s.issuer.enqueue(refused());

    // AC-2
    assert_eq!(send(&s.gateway, &s.key).await, 200);

    assert_eq!(bearers(&s.upstream), [format!("Bearer {two}")]);
    assert!(!account(&s.gateway, "one").await.enabled);
    assert!(account(&s.gateway, "two").await.enabled);
}

#[tokio::test]
async fn a_refresh_that_ended_while_a_sign_in_was_stored_leaves_the_account_enabled() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let release = s.issuer.enqueue_held(refused());
    let before = s.issuer.seen().len();
    let sent = tokio::spawn({
        let request = client()
            .post(s.gateway.url(PATH))
            .bearer_auth(&s.key)
            .body("{}");
        async move { request.send().await.unwrap().status().as_u16() }
    });
    until_seen(&s.issuer, before + 1).await;

    // AC-3
    let signed = sign_in(&s.gateway, &s.issuer, "one", "signed", 3600).await;
    release.send(()).unwrap();

    assert_eq!(sent.await.unwrap(), 200);
    assert!(account(&s.gateway, "one").await.enabled);
    assert_eq!(bearers(&s.upstream), [format!("Bearer {signed}")]);
}

#[tokio::test]
async fn a_refresh_that_failed_for_now_with_four_minutes_left_uses_the_tokens() {
    let s = setup().await;
    let token = sign_in(&s.gateway, &s.issuer, "one", "old", 240).await;
    s.issuer.enqueue(reply(503, json!({})));

    // AC-4
    assert_eq!(send(&s.gateway, &s.key).await, 200);

    assert_eq!(refreshes(&s.issuer), 1);
    assert_eq!(bearers(&s.upstream), [format!("Bearer {token}")]);
}

#[tokio::test]
async fn a_refresh_that_failed_for_now_on_expired_tokens_rests_the_account() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    let two = sign_in(&s.gateway, &s.issuer, "two", "second", 7200).await;
    s.gateway.clock.advance(EXPIRED);
    s.issuer.enqueue(reply(503, json!({})));

    // AC-5
    assert_eq!(send(&s.gateway, &s.key).await, 200);

    let one = account(&s.gateway, "one").await;
    assert!(one.enabled);
    assert_eq!(
        s.gateway.pool.cooling_reason(one.id),
        Some(CoolingReason::Transient)
    );
    assert_eq!(bearers(&s.upstream), [format!("Bearer {two}")]);
}

#[tokio::test]
async fn a_refresh_that_failed_for_now_on_the_only_account_gets_a_502() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    s.issuer.enqueue(reply(503, json!({})));

    // AC-6
    assert_eq!(send(&s.gateway, &s.key).await, 502);

    assert!(account(&s.gateway, "one").await.enabled);
    assert!(s.upstream.seen().is_empty());
}

#[tokio::test]
async fn two_requests_within_thirty_seconds_after_a_failure_send_no_refresh() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    s.issuer.enqueue(reply(503, json!({})));
    assert_eq!(send(&s.gateway, &s.key).await, 502);
    assert_eq!(refreshes(&s.issuer), 1);
    let id = account(&s.gateway, "one").await.id;

    // AC-7: the rest is cleared so that only the 30 seconds hold it back.
    s.gateway.clock.advance(Duration::from_secs(10));
    s.gateway.pool.clear(id);
    assert_eq!(send(&s.gateway, &s.key).await, 502);
    s.gateway.clock.advance(Duration::from_secs(10));
    s.gateway.pool.clear(id);
    assert_eq!(send(&s.gateway, &s.key).await, 502);

    assert_eq!(refreshes(&s.issuer), 1);
}

#[tokio::test]
async fn a_request_after_thirty_seconds_makes_the_issuer_receive_another_refresh() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    s.issuer.enqueue(reply(503, json!({})));
    assert_eq!(send(&s.gateway, &s.key).await, 502);
    let new = jwt("new");
    s.issuer.enqueue(renewed(&new, "r-new"));

    // AC-8
    s.gateway.clock.advance(Duration::from_secs(31));
    assert_eq!(send(&s.gateway, &s.key).await, 200);

    assert_eq!(refreshes(&s.issuer), 2);
    assert_eq!(bearers(&s.upstream), [format!("Bearer {new}")]);
}

#[tokio::test]
async fn without_a_client_id_expired_tokens_get_a_502_and_the_account_stays() {
    // A sign-in needs the client id, so a second gateway without one serves
    // the same database.
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    let bare = s
        .gateway
        .second(&config(&s.issuer, &s.upstream, false))
        .await;
    bare.clock.advance(EXPIRED);
    let before = s.issuer.seen().len();

    // AC-9
    assert_eq!(send(&bare, &s.key).await, 502);

    assert!(account(&bare, "one").await.enabled);
    assert_eq!(s.issuer.seen().len(), before);
    assert!(s.upstream.seen().is_empty());
}

#[tokio::test]
async fn a_disable_the_database_refuses_is_tried_again() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let release = s.issuer.enqueue_held(refused());
    let before = s.issuer.seen().len();
    let sent = tokio::spawn({
        let request = client()
            .post(s.gateway.url(PATH))
            .bearer_auth(&s.key)
            .body("{}");
        async move { request.send().await.unwrap().status().as_u16() }
    });
    until_seen(&s.issuer, before + 1).await;
    let db = &s.gateway.db;
    db.execute(
        "CREATE TRIGGER refuse BEFORE UPDATE OF enabled ON accounts
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER refuse BEFORE UPDATE OF enabled ON accounts
         FOR EACH ROW EXECUTE FUNCTION refuse();",
    )
    .await;
    release.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(account(&s.gateway, "one").await.enabled);
    db.execute("DROP TRIGGER refuse;", "DROP TRIGGER refuse ON accounts;")
        .await;

    assert_eq!(sent.await.unwrap(), 503);
    assert!(!account(&s.gateway, "one").await.enabled);
}
