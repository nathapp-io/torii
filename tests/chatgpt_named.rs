//! What the commands and the accounts page say about ChatGPT accounts: they
//! name `torii account login`, not `torii account add` or `replace`.

mod common;

use std::path::Path;
use std::process::Output;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::ui::Ui;
use common::{
    ANY_PORT, Canned, FakeUpstream, Served, TestDb, TestGateway, give_key, torii, torii_serve,
};
use serde_json::{Value, json};
use torii::secret::MasterKey;
use tower::ServiceExt;

const USER_CODE: &str = "ABCD-EFGH";
const REFRESH: &str = "refresh-token-secret";

/// A config with a ChatGPT provider `codex` and an `api_key` one `plain`.
fn toml(issuer: &str) -> String {
    format!(
        "[chatgpt]\nclient_id = \"test-client\"\nissuer = \"{issuer}\"\n\
         [providers.codex]\nbase_url = \"http://127.0.0.1:9\"\nauth = \"chatgpt\"\n\
         [providers.plain]\nbase_url = \"http://127.0.0.1:9\"\n"
    )
}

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

fn approved() -> Canned {
    let body = json!({"authorization_code": "code-secret", "code_verifier": "verifier"});
    reply(200, body)
}

fn tokens() -> Canned {
    let body = json!({"access_token": jwt(), "refresh_token": REFRESH, "expires_in": 3600});
    reply(200, body)
}

async fn gateway_for(upstream: &FakeUpstream) -> TestGateway {
    TestGateway::start(&toml(&format!("http://{}", upstream.addr))).await
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn ran(output: Output) -> Ran {
    Ran {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// The built binary, off the runtime's thread so that the gateway in this
/// process answers it.
async fn cli(home: &Path, args: &[&str]) -> Ran {
    let home = home.to_path_buf();
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let output = tokio::task::spawn_blocking(move || torii(&home).args(args).output().unwrap())
        .await
        .unwrap();
    ran(output)
}

/// The built binary with the variables of the database under test.
async fn run(home: &Path, db: &TestDb, args: &[&str]) -> Ran {
    let home = home.to_path_buf();
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let envs = db.envs();
    let output = tokio::task::spawn_blocking(move || {
        let mut command = torii(&home);
        command.args(args).env("HOME", &home).envs(envs);
        assert_cmd::Command::from_std(command)
            .write_stdin(Vec::new())
            .timeout(Duration::from_secs(30))
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    ran(output)
}

/// A call to the admin router, without a socket.
async fn admin(gateway: &TestGateway, method: &str, target: &str, body: Value) -> (u16, Value) {
    let app = torii::admin::build_admin_app(gateway.gateway.clone());
    let request = Request::builder()
        .method(method)
        .uri(target)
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

/// An account put straight into the database, holding `secret` as it is.
async fn insert(db: &TestDb, provider: &str, name: &str, kind: &str, secret: &[u8]) -> i64 {
    let hex: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
    let insert = |secret: String| {
        format!(
            "INSERT INTO accounts (provider, name, kind, secret, position)
             SELECT '{provider}', '{name}', '{kind}', {secret},
                 COALESCE(MAX(position) + 1, 0)
             FROM accounts WHERE provider = '{provider}'"
        )
    };
    db.execute(
        &insert(format!("X'{hex}'")),
        &insert(format!("decode('{hex}', 'hex')")),
    )
    .await;
    let id = format!("SELECT id FROM accounts WHERE provider = '{provider}' AND name = '{name}'");
    db.rows(&id).await[0][0].int().expect("an id")
}

/// A home whose key is not the one its accounts were sealed with, as after a
/// lost master key.
async fn lost_key_home() -> (tempfile::TempDir, TestDb, MasterKey) {
    let home = tempfile::TempDir::new().unwrap();
    let db = TestDb::new(home.path()).await;
    std::fs::write(home.path().join("config.toml"), ANY_PORT).unwrap();
    give_key(home.path());
    let old = MasterKey::load(&home.path().join("master.key")).unwrap();
    let _tables = db.store().await;
    let new = MasterKey::generate();
    std::fs::write(home.path().join("master.key"), new.to_base64()).unwrap();
    (home, db, old)
}

#[tokio::test]
async fn a_secret_cannot_be_added_to_a_chatgpt_provider() {
    let upstream = FakeUpstream::start().await;
    let gateway = gateway_for(&upstream).await;

    let body = json!({"provider": "codex", "name": "first", "secret": "sk-one"});
    let (status, reply) = admin(&gateway, "POST", "/accounts", body).await;

    assert_eq!(status, 400, "{reply}");
    let said = reply["error"].as_str().unwrap();
    assert!(said.contains("torii account login"), "{said}");
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
    // An `api_key` provider still takes a secret.
    let plain = json!({"provider": "plain", "name": "second", "secret": "sk-two"});
    assert_eq!(admin(&gateway, "POST", "/accounts", plain).await.0, 200);
}

#[tokio::test]
async fn a_chatgpt_secret_cannot_be_replaced_and_stays_as_it_was() {
    let upstream = FakeUpstream::start().await;
    let gateway = gateway_for(&upstream).await;
    let path = gateway.home.path().join("master.key");
    let sealed = MasterKey::load_or_create(&path).unwrap().seal(b"tokens");
    let id = insert(&gateway.db, "codex", "first", "chatgpt", &sealed).await;

    let body = json!({"secret": "sk-new"});
    let (status, reply) = admin(&gateway, "PUT", &format!("/accounts/{id}/secret"), body).await;

    assert_eq!(status, 400, "{reply}");
    let said = reply["error"].as_str().unwrap();
    assert!(said.contains("torii account login"), "{said}");
    assert_eq!(gateway.store.account_secret(id).await.unwrap(), sealed);
    let account = gateway.store.list_accounts(None).await.unwrap().remove(0);
    assert!(account.enabled, "the account was left enabled");
    // The kind is for the web UI; a listing for the CLI does not carry it.
    let (status, listed) = admin(&gateway, "GET", "/accounts", Value::Null).await;
    assert_eq!(status, 200, "{listed}");
    assert!(listed[0].get("kind").is_none(), "{listed}");
}

#[tokio::test]
async fn the_accounts_page_offers_a_sign_in_for_an_unreadable_chatgpt_account() {
    let upstream = FakeUpstream::start().await;
    let ui = Ui::over(&toml(&format!("http://{}", upstream.addr))).await;
    let gateway = &ui.gateway;
    let id = insert(
        &gateway.db,
        "codex",
        "first",
        "chatgpt",
        b"not sealed by this key",
    )
    .await;
    let session = ui.sign_in().await;

    let reply = ui
        .get(&format!("{}accounts", session.path), Some(&session.cookie))
        .await;

    assert_eq!(reply.status, 200);
    assert!(
        reply.body.contains("torii account login codex first"),
        "{}",
        reply.body
    );
    assert!(
        !reply.body.contains(&format!("torii account replace {id}")),
        "{}",
        reply.body
    );
}

#[tokio::test]
async fn the_accounts_page_offers_a_sign_in_for_a_chatgpt_provider_and_add_for_another() {
    let upstream = FakeUpstream::start().await;
    let ui = Ui::over(&toml(&format!("http://{}", upstream.addr))).await;
    let session = ui.sign_in().await;

    let reply = ui
        .get(&format!("{}accounts", session.path), Some(&session.cookie))
        .await;

    assert_eq!(reply.status, 200);
    for said in [
        "torii account login codex &lt;name&gt;",
        "torii account add plain &lt;name&gt;",
    ] {
        assert!(reply.body.contains(said), "{said}: {}", reply.body);
    }
    for said in ["torii account add codex", "torii account login plain"] {
        assert!(!reply.body.contains(said), "{said}: {}", reply.body);
    }
}

#[tokio::test]
async fn a_reset_prints_a_sign_in_for_a_chatgpt_account_and_a_replace_for_an_api_key_one() {
    let (home, db, old) = lost_key_home().await;
    let secret = old.seal(b"sk-marker");
    insert(&db, "codex", "first", "chatgpt", &secret).await;
    insert(&db, "plain", "second", "api_key", &secret).await;

    let ran = run(
        home.path(),
        &db,
        &["master-key", "reset", "--discard-secrets"],
    )
    .await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "torii account login codex first\ntorii account replace 2  # plain second\n"
    );
}

#[tokio::test]
async fn a_reset_replaces_control_characters_in_the_sign_in_it_prints() {
    let (home, db, old) = lost_key_home().await;
    let secret = old.seal(b"sk-marker");
    insert(&db, "co\u{1b}dex", "fi\u{1}rst", "chatgpt", &secret).await;

    let ran = run(
        home.path(),
        &db,
        &["master-key", "reset", "--discard-secrets"],
    )
    .await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "torii account login co?dex fi?rst\n");
}

#[tokio::test]
async fn enabling_a_chatgpt_account_without_a_secret_names_the_sign_in() {
    let upstream = FakeUpstream::start().await;
    let gateway = gateway_for(&upstream).await;
    let codex = insert(&gateway.db, "codex", "first", "chatgpt", b"").await;
    let plain = insert(&gateway.db, "plain", "second", "api_key", b"").await;
    let home = gateway.home.path();

    let chatgpt = cli(home, &["account", "enable", &codex.to_string()]).await;
    let api_key = cli(home, &["account", "enable", &plain.to_string()]).await;

    assert_eq!(chatgpt.code, Some(1), "{}", chatgpt.stderr);
    assert!(
        chatgpt.stderr.contains("torii account login"),
        "{}",
        chatgpt.stderr
    );
    assert!(
        !chatgpt.stderr.contains("torii account replace"),
        "{}",
        chatgpt.stderr
    );
    assert_eq!(api_key.code, Some(1), "{}", api_key.stderr);
    let kept = "the account has no secret; give it one with `torii account replace`";
    assert!(api_key.stderr.contains(kept), "{}", api_key.stderr);
}

#[tokio::test]
async fn a_sign_in_after_a_reset_keeps_the_account_id_and_enables_it() {
    let upstream = FakeUpstream::start().await;
    let home = tempfile::TempDir::new().unwrap();
    let db = TestDb::new(home.path()).await;
    let config = format!("{ANY_PORT}\n{}", toml(&format!("http://{}", upstream.addr)));
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    give_key(home.path());
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    upstream.enqueue(started("dev-1"));
    upstream.enqueue(approved());
    upstream.enqueue(tokens());
    let first = run(
        home.path(),
        &db,
        &["account", "login", "codex", "first", "--device-code"],
    )
    .await;
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let id = db.store().await.list_accounts(None).await.unwrap()[0].id;
    served.stop();
    // A reset with another key empties the secret and disables the account.
    let new = MasterKey::generate();
    std::fs::write(home.path().join("master.key"), new.to_base64()).unwrap();
    let reset = run(
        home.path(),
        &db,
        &["master-key", "reset", "--discard-secrets"],
    )
    .await;
    assert_eq!(reset.code, Some(0), "{}", reset.stderr);
    let emptied = db.store().await.list_accounts(None).await.unwrap();
    assert_eq!((emptied[0].id, emptied[0].enabled), (id, false));
    assert!(
        db.store()
            .await
            .account_secret(id)
            .await
            .unwrap()
            .is_empty()
    );

    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    upstream.enqueue(started("dev-2"));
    upstream.enqueue(approved());
    upstream.enqueue(tokens());
    let again = run(
        home.path(),
        &db,
        &["account", "login", "codex", "first", "--device-code"],
    )
    .await;
    let after = db.store().await.list_accounts(None).await.unwrap();
    let secret = db.store().await.account_secret(id).await.unwrap();
    served.stop();

    assert_eq!(again.code, Some(0), "{}", again.stderr);
    let last = again.stderr.trim_end().lines().last().unwrap().to_string();
    assert_eq!(last, format!("signed in as account {id}"));
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, id);
    assert!(after[0].enabled);
    assert!(!secret.is_empty());
}
