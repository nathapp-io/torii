//! `openai-codex` without a line of config: signing in with one command, and
//! what a provider that nobody uses leaves alone.

mod common;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Canned, FakeUpstream, TestGateway, torii};
use serde_json::{Value, json};
use torii::config::CODEX_CLIENT_ID;

const UNPRICED: &str = "provider openai-codex has no prices configured";

fn reply(body: Value) -> Canned {
    Canned::new(200, &[], vec![body.to_string().into_bytes()])
}

/// The replies of a sign-in that is approved at once.
fn approve(issuer: &FakeUpstream) {
    let claims = r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct-1"}}"#;
    let access = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims));
    issuer.enqueue(reply(
        json!({"device_auth_id": "dev-1", "user_code": "ABCD-EFGH", "interval": "0"}),
    ));
    issuer.enqueue(reply(
        json!({"authorization_code": "code", "code_verifier": "verifier"}),
    ));
    issuer.enqueue(reply(
        json!({"access_token": access, "refresh_token": "refresh", "expires_in": 3600}),
    ));
}

/// A gateway whose config names only the issuer, so that no test asks a real one.
async fn gateway_for(issuer: &FakeUpstream) -> TestGateway {
    TestGateway::start(&format!("[chatgpt]\nissuer = \"http://{}\"\n", issuer.addr)).await
}

/// The command's error output. It must succeed.
async fn ok(gateway: &TestGateway, args: &[&str]) -> String {
    let home = gateway.home.path().to_path_buf();
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let output = torii(&home).args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn one_command_signs_in_without_any_setting() {
    let issuer = FakeUpstream::start().await;
    approve(&issuer);
    let gateway = gateway_for(&issuer).await;

    ok(
        &gateway,
        &["account", "login", "openai-codex", "--device-code"],
    )
    .await;

    let accounts = gateway.store.list_accounts(None).await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].provider, "openai-codex");
    assert_eq!(accounts[0].name, "main");
    assert!(accounts[0].enabled);
    let asked: Value = serde_json::from_slice(&issuer.seen()[0].body).unwrap();
    assert_eq!(asked["client_id"], CODEX_CLIENT_ID);
}

#[tokio::test]
async fn a_cost_limit_warns_about_openai_codex_only_once_it_is_used() {
    let issuer = FakeUpstream::start().await;
    approve(&issuer);
    let gateway = gateway_for(&issuer).await;
    let create = |label| ["key", "create", label, "--limit", "day:cost=1"];

    let before = ok(&gateway, &create("before")).await;
    let named = [&create("named")[..], &["--providers", "openai-codex"]].concat();
    let named = ok(&gateway, &named).await;
    ok(
        &gateway,
        &["account", "login", "openai-codex", "--device-code"],
    )
    .await;
    let after = ok(&gateway, &create("after")).await;

    assert!(!before.contains(UNPRICED), "{before}");
    assert!(named.contains(UNPRICED), "{named}");
    assert!(after.contains(UNPRICED), "{after}");
}
