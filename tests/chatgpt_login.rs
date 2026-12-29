//! A ChatGPT sign-in from end to end: the command, the two admin routes and
//! what the gateway keeps and logs.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Canned, FakeUpstream, TestGateway, torii};
use serde_json::{Value, json};
use torii::chatgpt::tokens::ChatGptTokens;
use torii::secret::MasterKey;
use tower::ServiceExt;
use tracing::Level;
use tracing::subscriber::NoSubscriber;

const USER_CODE: &str = "ABCD-EFGH";
const AUTH_CODE: &str = "authorization-code-secret";
const REFRESH: &str = "refresh-token-secret";

fn jwt() -> String {
    let claims = r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct-1"}}"#;
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims))
}

fn reply(status: u16, body: Value) -> Canned {
    Canned::new(status, &[], vec![body.to_string().into_bytes()])
}

fn started(id: &str) -> Canned {
    let body = json!({"device_auth_id": id, "user_code": USER_CODE, "interval": "0"});
    reply(200, body)
}

fn pending() -> Canned {
    reply(403, json!({}))
}

fn approved() -> Canned {
    let body = json!({"authorization_code": AUTH_CODE, "code_verifier": "verifier"});
    reply(200, body)
}

fn tokens() -> Canned {
    let body = json!({"access_token": jwt(), "refresh_token": REFRESH, "expires_in": 3600});
    reply(200, body)
}

fn config(issuer: &str, client_id: bool) -> String {
    let id = if client_id {
        "client_id = \"test-client\"\n"
    } else {
        ""
    };
    format!(
        "[chatgpt]\n{id}issuer = \"{issuer}\"\n\
         [providers.codex]\nbase_url = \"http://127.0.0.1:9\"\nauth = \"chatgpt\"\n\
         [providers.plain]\nbase_url = \"http://127.0.0.1:9\"\n"
    )
}

async fn gateway_for(upstream: &FakeUpstream) -> TestGateway {
    TestGateway::start(&config(&format!("http://{}", upstream.addr), true)).await
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn cli(gateway: &TestGateway, args: &[&str]) -> Ran {
    let home = gateway.home.path().to_path_buf();
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let output = torii(&home).args(args).output().unwrap();
        Ran {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    })
    .await
    .unwrap()
}

async fn login(gateway: &TestGateway, name: &str) -> Ran {
    cli(gateway, &["account", "login", "codex", name]).await
}

/// A call to the admin router, without a socket.
async fn admin(gateway: &TestGateway, path: &str, body: Value) -> (u16, Value) {
    let app = torii::admin::build_admin_app(gateway.gateway.clone());
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn start(gateway: &TestGateway, name: &str) -> (u16, Value) {
    let body = json!({"provider": "codex", "name": name});
    admin(gateway, "/logins", body).await
}

async fn poll(gateway: &TestGateway, id: &str) -> (u16, Value) {
    admin(gateway, &format!("/logins/{id}/poll"), json!({})).await
}

fn id_of(reply: &Value) -> String {
    reply["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn login_prints_the_code_and_stores_the_tokens_the_issuer_gave() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(started("dev-1"));
    upstream.enqueue(pending());
    upstream.enqueue(approved());
    upstream.enqueue(tokens());
    let gateway = gateway_for(&upstream).await;

    let ran = login(&gateway, "first").await;

    // AC-1
    let line = format!(
        "Open http://{}/codex/device and enter the code {USER_CODE}\n",
        upstream.addr
    );
    assert!(ran.stdout.starts_with(&line), "{}", ran.stdout);
    assert!(
        ran.stdout.contains("valid for 15 minutes"),
        "{}",
        ran.stdout
    );
    // AC-3
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let accounts = gateway.store.list_accounts(None).await.unwrap();
    assert_eq!(accounts.len(), 1);
    let last = ran.stderr.trim_end().lines().last().unwrap().to_string();
    assert_eq!(last, format!("signed in as account {}", accounts[0].id));
    // AC-2
    let listed = cli(&gateway, &["account", "list"]).await;
    let row = listed.stdout.lines().find(|l| l.contains("first")).unwrap();
    assert!(row.contains("active"), "{}", listed.stdout);
    let master = MasterKey::load_or_create(&gateway.home.path().join("master.key")).unwrap();
    let sealed = gateway.store.account_secret(accounts[0].id).await.unwrap();
    let stored = ChatGptTokens::from_json(&master.open(&sealed).unwrap()).unwrap();
    assert_eq!(stored.access_token, jwt());
    assert_eq!(stored.refresh_token, REFRESH);
    assert_eq!(stored.account_id, "acct-1");
}

#[tokio::test]
async fn login_for_a_disabled_account_keeps_its_id_and_enables_it() {
    let upstream = FakeUpstream::start().await;
    let gateway = gateway_for(&upstream).await;
    upstream.enqueue(started("dev-0"));
    upstream.enqueue(approved());
    upstream.enqueue(tokens());
    let first = login(&gateway, "first").await;
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let account = gateway.store.list_accounts(None).await.unwrap().remove(0);
    gateway
        .store
        .set_account_enabled(account.id, false, Some("ended"))
        .await
        .unwrap();
    upstream.enqueue(started("dev-1"));
    upstream.enqueue(approved());
    upstream.enqueue(tokens());

    let ran = login(&gateway, "first").await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let accounts = gateway.store.list_accounts(None).await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].id, account.id);
    assert!(accounts[0].enabled);
}

#[tokio::test]
async fn login_without_a_client_id_is_refused_before_the_issuer_is_asked() {
    let upstream = FakeUpstream::start().await;
    let toml = config(&format!("http://{}", upstream.addr), false);
    let gateway = TestGateway::start(&toml).await;

    let ran = login(&gateway, "first").await;

    assert_eq!(ran.code, Some(1));
    assert!(ran.stderr.contains("chatgpt.client_id"), "{}", ran.stderr);
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn login_for_another_kind_of_provider_says_to_use_add() {
    let upstream = FakeUpstream::start().await;
    let gateway = gateway_for(&upstream).await;

    let ran = cli(&gateway, &["account", "login", "plain", "first"]).await;

    assert_eq!(ran.code, Some(1));
    assert!(ran.stderr.contains("torii account add"), "{}", ran.stderr);
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn login_with_an_issuer_that_cannot_be_reached_stores_nothing() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let gateway = TestGateway::start(&config(&format!("http://{address}"), true)).await;

    let ran = login(&gateway, "first").await;

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.starts_with("torii: "), "{}", ran.stderr);
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
    let listed = cli(&gateway, &["account", "list"]).await;
    assert!(!listed.stdout.contains("first"), "{}", listed.stdout);
}

#[tokio::test]
async fn polling_after_fifteen_minutes_says_the_code_has_run_out() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(started("dev-1"));
    let gateway = gateway_for(&upstream).await;
    let (status, made) = start(&gateway, "first").await;
    assert_eq!(status, 200, "{made}");
    gateway.clock.advance(Duration::from_secs(15 * 60 + 1));

    let (status, body) = poll(&gateway, &id_of(&made)).await;

    assert!(status >= 400, "{status}");
    assert!(
        body["error"].as_str().unwrap().contains("run out"),
        "{body}"
    );
    assert_eq!(upstream.seen().len(), 1, "the issuer was asked to poll");
}

#[tokio::test]
async fn a_newer_sign_in_for_the_same_name_replaces_the_earlier() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(started("dev-1"));
    upstream.enqueue(started("dev-2"));
    let gateway = gateway_for(&upstream).await;
    let (_, first) = start(&gateway, "first").await;
    let (_, second) = start(&gateway, "first").await;
    assert_ne!(first["id"], second["id"]);
    assert_eq!(id_of(&first).len(), 32);

    let (status, _) = poll(&gateway, &id_of(&first)).await;

    assert_eq!(status, 404);
}

#[tokio::test]
async fn the_oldest_of_seventeen_sign_ins_is_forgotten() {
    let upstream = FakeUpstream::start().await;
    for n in 0..17 {
        upstream.enqueue(started(&format!("dev-{n}")));
    }
    let gateway = gateway_for(&upstream).await;
    let mut ids = Vec::new();
    for n in 0..17 {
        let (status, made) = start(&gateway, &format!("name{n}")).await;
        assert_eq!(status, 200, "{made}");
        ids.push(id_of(&made));
    }

    let (status, _) = poll(&gateway, &ids[0]).await;

    assert_eq!(status, 404);
    assert_eq!(upstream.seen().len(), 17);
}

#[tokio::test]
async fn a_sign_in_for_an_unknown_provider_or_a_bad_name_asks_nothing() {
    let upstream = FakeUpstream::start().await;
    let gateway = gateway_for(&upstream).await;

    let body = json!({"provider": "absent", "name": "first"});
    assert_eq!(admin(&gateway, "/logins", body).await.0, 404);
    assert_eq!(start(&gateway, "Bad Name").await.0, 400);

    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn a_sign_in_for_the_name_of_an_api_key_account_is_a_conflict() {
    let upstream = FakeUpstream::start().await;
    let gateway = gateway_for(&upstream).await;
    gateway.account("codex", "first", "sk-one").await;

    assert_eq!(start(&gateway, "first").await.0, 409);

    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn an_issuer_error_ends_the_sign_in() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(started("dev-1"));
    upstream.enqueue(reply(500, json!({})));
    let gateway = gateway_for(&upstream).await;
    let (_, made) = start(&gateway, "first").await;
    let id = id_of(&made);

    let (status, body) = poll(&gateway, &id).await;

    assert!(status >= 400);
    assert!(body["error"].as_str().unwrap().contains("500"), "{body}");
    assert_eq!(poll(&gateway, &id).await.0, 404);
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

#[tokio::test]
async fn the_log_of_a_sign_in_holds_no_code_and_no_token() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(Level::INFO)
        .with_writer(move || writer.clone())
        .finish();
    // A second one, so a log site is not cached as disabled by another thread.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(started("dev-1"));
    upstream.enqueue(approved());
    upstream.enqueue(tokens());
    let gateway = gateway_for(&upstream).await;
    let (_, made) = start(&gateway, "first").await;

    let (status, done) = poll(&gateway, &id_of(&made)).await;

    assert_eq!(status, 200, "{done}");
    assert_eq!(done["state"], "done");
    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("signed in"), "nothing was logged: {text}");
    for secret in [USER_CODE, AUTH_CODE, REFRESH, jwt().as_str()] {
        assert!(!text.contains(secret), "{text}");
    }
}

#[tokio::test]
async fn a_poll_under_way_when_a_newer_sign_in_replaces_it_stores_nothing() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(started("dev-1"));
    let release = upstream.enqueue_held(approved());
    upstream.enqueue(started("dev-2"));
    upstream.enqueue(tokens());
    let gateway = gateway_for(&upstream).await;
    let (_, made) = start(&gateway, "first").await;
    let id = id_of(&made);
    let app = gateway.gateway.clone();
    let slow = tokio::spawn(async move {
        let app = torii::admin::build_admin_app(app);
        let request = Request::post(format!("/logins/{id}/poll"))
            .body(Body::empty())
            .unwrap();
        app.oneshot(request).await.unwrap().status().as_u16()
    });
    while upstream.seen().len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (status, _) = start(&gateway, "first").await;
    assert_eq!(status, 200);
    release.send(()).unwrap();

    assert_eq!(slow.await.unwrap(), 404);
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_second_poll_while_one_is_under_way_is_refused() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(started("dev-1"));
    let release = upstream.enqueue_held(pending());
    let gateway = gateway_for(&upstream).await;
    let (_, made) = start(&gateway, "first").await;
    let id = id_of(&made);
    let (g, first) = (gateway.gateway.clone(), id.clone());
    let slow = tokio::spawn(async move {
        let app = torii::admin::build_admin_app(g);
        let request = Request::post(format!("/logins/{first}/poll"))
            .body(Body::empty())
            .unwrap();
        app.oneshot(request).await.unwrap().status().as_u16()
    });
    while upstream.seen().len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(poll(&gateway, &id).await.0, 409);
    release.send(()).unwrap();
    assert_eq!(slow.await.unwrap(), 200);
}

#[tokio::test]
async fn a_poll_that_crosses_the_deadline_stores_nothing() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(started("dev-1"));
    let release = upstream.enqueue_held(approved());
    upstream.enqueue(tokens());
    let gateway = gateway_for(&upstream).await;
    let (_, made) = start(&gateway, "first").await;
    let id = id_of(&made);
    let app = gateway.gateway.clone();
    let slow = tokio::spawn(async move {
        let app = torii::admin::build_admin_app(app);
        let request = Request::post(format!("/logins/{id}/poll"))
            .body(Body::empty())
            .unwrap();
        app.oneshot(request).await.unwrap().status().as_u16()
    });
    while upstream.seen().len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    gateway.clock.advance(Duration::from_secs(15 * 60 + 1));
    release.send(()).unwrap();

    assert_eq!(slow.await.unwrap(), 410);
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
}
