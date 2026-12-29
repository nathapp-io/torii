//! Signing in with a browser: the command waits on a loopback port for the
//! issuer to send the browser back, and the gateway trades the code.

mod common;

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Stdio};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Canned, FakeUpstream, TestGateway, torii};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use torii::config::CODEX_CLIENT_ID;
use tower::ServiceExt;
use url::Url;

fn tokens() -> Canned {
    let claims = r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct-1"}}"#;
    let access = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims));
    let body = json!({"access_token": access, "refresh_token": "refresh", "expires_in": 3600});
    Canned::new(200, &[], vec![body.to_string().into_bytes()])
}

async fn gateway_for(issuer: &FakeUpstream) -> TestGateway {
    TestGateway::start(&format!("[chatgpt]\nissuer = \"http://{}\"\n", issuer.addr)).await
}

fn value(url: &Url, name: &str) -> String {
    let found = url.query_pairs().find(|(key, _)| key == name);
    found.unwrap_or_else(|| panic!("no {name}")).1.into_owned()
}

fn form(body: &[u8], name: &str) -> String {
    let found = url::form_urlencoded::parse(body).find(|(key, _)| key == name);
    found.unwrap_or_else(|| panic!("no {name}")).1.into_owned()
}

/// `torii account login` on a free port, stopped when dropped.
struct Command {
    child: Child,
    out: BufReader<ChildStdout>,
    url: Url,
}

impl Drop for Command {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Command {
    async fn start(gateway: &TestGateway) -> Command {
        let home = gateway.home.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let mut child = torii(&home)
                .args(["account", "login", "openai-codex", "--callback-port", "0"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut out = BufReader::new(child.stdout.take().unwrap());
            let url = loop {
                let mut line = String::new();
                assert_ne!(out.read_line(&mut line).unwrap(), 0, "no link was printed");
                if let Ok(url) = Url::parse(line.trim()) {
                    break url;
                }
            };
            Command { child, out, url }
        })
        .await
        .unwrap()
    }

    /// Where the issuer sends the browser, with `query`.
    async fn back(&self, query: &[(&str, &str)]) -> (u16, String) {
        let mut target = Url::parse(&value(&self.url, "redirect_uri")).unwrap();
        // The command listens on this address; the name may mean another one.
        target.set_host(Some("127.0.0.1")).unwrap();
        target.query_pairs_mut().extend_pairs(query);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let reply = client.get(target).send().await.unwrap();
        (reply.status().as_u16(), reply.text().await.unwrap())
    }

    /// The exit code and the error output, once it has ended.
    async fn end(mut self) -> (Option<i32>, String) {
        let ended = tokio::task::spawn_blocking(move || {
            let mut rest = String::new();
            self.out.read_to_string(&mut rest).unwrap();
            let mut errors = String::new();
            let mut stderr = self.child.stderr.take().unwrap();
            stderr.read_to_string(&mut errors).unwrap();
            (self.child.wait().unwrap().code(), errors)
        });
        let limit = Duration::from_secs(20);
        tokio::time::timeout(limit, ended).await.unwrap().unwrap()
    }
}

#[tokio::test]
async fn the_browser_comes_back_and_the_account_is_signed_in() {
    let issuer = FakeUpstream::start().await;
    issuer.enqueue(tokens());
    let gateway = gateway_for(&issuer).await;
    let command = Command::start(&gateway).await;

    let url = command.url.clone();
    assert_eq!(url.path(), "/oauth/authorize");
    assert_eq!(value(&url, "client_id"), CODEX_CLIENT_ID);
    assert_eq!(value(&url, "response_type"), "code");
    assert_eq!(value(&url, "code_challenge_method"), "S256");
    let redirect = value(&url, "redirect_uri");
    assert!(redirect.starts_with("http://localhost:"), "{redirect}");
    assert!(redirect.ends_with("/auth/callback"), "{redirect}");
    // Nothing is asked of the issuer before the browser is back.
    assert!(issuer.seen().is_empty());

    let state = value(&url, "state");
    let (status, page) = command.back(&[("code", "code-1"), ("state", &state)]).await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("Signed in"), "{page}");
    let (code, errors) = command.end().await;
    assert_eq!(code, Some(0), "{errors}");
    assert!(errors.contains("signed in as account"), "{errors}");

    let accounts = gateway.store.list_accounts(None).await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].name, "main");
    let seen = issuer.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path_and_query, "/oauth/token");
    assert_eq!(form(&seen[0].body, "code"), "code-1");
    assert_eq!(form(&seen[0].body, "redirect_uri"), redirect);
    let verifier = form(&seen[0].body, "code_verifier");
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    assert_eq!(challenge, value(&url, "code_challenge"));
}

#[tokio::test]
async fn a_request_with_another_state_is_refused_and_the_sign_in_goes_on() {
    let issuer = FakeUpstream::start().await;
    issuer.enqueue(tokens());
    let gateway = gateway_for(&issuer).await;
    let command = Command::start(&gateway).await;

    let (status, page) = command.back(&[("code", "zz"), ("state", "zz-other")]).await;
    assert_eq!(status, 400);
    assert!(!page.contains("zz"), "{page}");
    assert!(issuer.seen().is_empty());

    let state = value(&command.url, "state");
    let (status, _) = command.back(&[("code", "code-1"), ("state", &state)]).await;
    assert_eq!(status, 200);
    assert_eq!(command.end().await.0, Some(0));
}

#[tokio::test]
async fn a_refusal_in_the_browser_ends_the_command() {
    let issuer = FakeUpstream::start().await;
    let gateway = gateway_for(&issuer).await;
    let command = Command::start(&gateway).await;

    let state = value(&command.url, "state");
    let query = [("error", "zz-denied"), ("state", state.as_str())];
    let (status, page) = command.back(&query).await;
    let (code, errors) = command.end().await;

    assert_eq!(status, 400);
    assert_eq!(code, Some(1));
    assert!(errors.contains("refused in the browser"), "{errors}");
    assert!(!page.contains("zz") && !errors.contains("zz"), "{errors}");
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_code_the_issuer_refuses_is_told_in_both_places() {
    let issuer = FakeUpstream::start().await;
    issuer.enqueue(Canned::new(400, &[], vec![b"{}".to_vec()]));
    let gateway = gateway_for(&issuer).await;
    let command = Command::start(&gateway).await;

    let state = value(&command.url, "state");
    let (status, page) = command.back(&[("code", "code-1"), ("state", &state)]).await;
    let (code, errors) = command.end().await;

    assert_eq!(status, 502, "{page}");
    assert_eq!(code, Some(1));
    assert!(errors.contains("exchange"), "{errors}");
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_port_in_use_names_the_other_way() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let gateway = gateway_for(&FakeUpstream::start().await).await;
    let home = gateway.home.path().to_path_buf();

    let output = tokio::task::spawn_blocking(move || {
        let args = ["account", "login", "openai-codex", "--callback-port", &port];
        torii(&home).args(args).output().unwrap()
    })
    .await
    .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(errors.contains("--device-code"), "{errors}");
}

async fn admin(gateway: &TestGateway, path: &str, body: Value) -> (u16, Value) {
    let app = torii::admin::build_admin_app(gateway.gateway.clone());
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let reply = app.oneshot(request).await.unwrap();
    let status = reply.status().as_u16();
    let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn the_gateway_checks_the_state_the_kind_and_the_time_itself() {
    let issuer = FakeUpstream::start().await;
    let gateway = gateway_for(&issuer).await;
    let new = json!({"provider": "openai-codex", "name": "main", "port": 1455});
    let (status, started) = admin(&gateway, "/logins/browser", new).await;
    assert_eq!(status, 200, "{started}");
    assert!(started.get("verifier").is_none() && started.get("code_verifier").is_none());
    let id = started["id"].as_str().unwrap();
    let finish = format!("/logins/{id}/finish");

    let wrong = json!({"code": "code-1", "state": "zz-other"});
    assert_eq!(admin(&gateway, &finish, wrong).await.0, 400);
    // It is no sign-in with a code to poll for.
    let polled = admin(&gateway, &format!("/logins/{id}/poll"), json!({})).await;
    assert_eq!(polled.0, 404);
    gateway.clock.advance(Duration::from_secs(15 * 60));
    let late = json!({"code": "code-1", "state": started["state"]});
    assert_eq!(admin(&gateway, &finish, late).await.0, 410);
    assert!(issuer.seen().is_empty());
}
