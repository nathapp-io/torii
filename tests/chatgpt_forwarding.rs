//! Requests on a ChatGPT sign-in: the path rule, the two headers and accounts
//! that do not fit their provider.

mod common;
#[path = "chatgpt_forwarding/quota.rs"]
mod quota;
#[allow(dead_code)]
#[path = "ledger/rows.rs"]
mod rows;

use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Canned, FakeUpstream, TestGateway};
use serde_json::{Value, json};
use tower::ServiceExt;

const NOT_FITTING: &str = "the provider's `auth` does not fit this account";

fn jwt(account: &str, marker: &str) -> String {
    let claims = format!(
        r#"{{"https://api.openai.com/auth":{{"chatgpt_account_id":"{account}"}},"m":"{marker}"}}"#
    );
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims))
}

fn reply(status: u16, body: Value) -> Canned {
    Canned::new(status, &[], vec![body.to_string().into_bytes()])
}

/// Both providers send to `upstream`; `codex` is the one under test.
fn config(issuer: &FakeUpstream, upstream: &FakeUpstream, base: &str, auth: &str) -> String {
    format!(
        "[chatgpt]\nclient_id = \"test-client\"\nissuer = \"http://{}\"\n\
         [providers.codex]\nbase_url = \"http://{}{base}\"\nauth = \"{auth}\"\n",
        issuer.addr, upstream.addr
    )
}

async fn admin(gateway: &TestGateway, request: Request<Body>) -> (u16, Value) {
    let app = torii::admin::build_admin_app(gateway.gateway.clone());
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

async fn post(gateway: &TestGateway, path: &str, body: Value) -> (u16, Value) {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    admin(gateway, request).await
}

/// A sign-in through `POST /logins` and its poll, as the CLI does.
async fn sign_in(
    gateway: &TestGateway,
    issuer: &FakeUpstream,
    name: &str,
    account: &str,
) -> String {
    let token = jwt(account, name);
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
        json!({"access_token": token, "refresh_token": "r", "expires_in": 3600}),
    ));
    let (status, made) = post(
        gateway,
        "/logins",
        json!({"provider": "codex", "name": name}),
    )
    .await;
    assert_eq!(status, 200, "{made}");
    let path = format!("/logins/{}/poll", made["id"].as_str().unwrap());
    let (status, done) = post(gateway, &path, json!({})).await;
    assert_eq!(status, 200, "{done}");
    token
}

async fn listed(gateway: &TestGateway) -> Vec<Value> {
    let (status, body) = admin(
        gateway,
        Request::get("/accounts").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body.as_array().unwrap().clone()
}

async fn reload(gateway: &TestGateway, config: &str) {
    std::fs::write(gateway.home.path().join("config.toml"), config).unwrap();
    gateway.gateway.reload().await.unwrap();
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

struct Setup {
    issuer: FakeUpstream,
    upstream: FakeUpstream,
    gateway: TestGateway,
    key: String,
}

async fn setup(base: &str) -> Setup {
    let issuer = FakeUpstream::start().await;
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&config(&issuer, &upstream, base, "chatgpt")).await;
    let key = gateway.key("caller").await;
    Setup {
        issuer,
        upstream,
        gateway,
        key,
    }
}

impl Setup {
    fn toml(&self, base: &str, auth: &str) -> String {
        config(&self.issuer, &self.upstream, base, auth)
    }

    async fn post(&self, path: &str, headers: &[(&str, &str)]) -> reqwest::Response {
        let mut request = client().post(self.gateway.url(path)).body("{}");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send().await.unwrap()
    }

    async fn responses(&self) -> reqwest::Response {
        let bearer = format!("Bearer {}", self.key);
        let path = "/p/codex/backend-api/codex/responses";
        self.post(path, &[("authorization", &bearer)]).await
    }
}

#[tokio::test]
async fn a_request_carries_the_access_token_and_the_accounts_id() {
    let s = setup("").await;
    let token = sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    let issuer_requests = s.issuer.seen().len();
    let bearer = format!("Bearer {}", s.key);

    let reply = s
        .post(
            "/p/codex/backend-api/codex/responses",
            &[("authorization", &bearer), ("chatgpt-account-id", "other")],
        )
        .await;

    assert_eq!(reply.status().as_u16(), 200);
    let seen = s.upstream.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path_and_query, "/backend-api/codex/responses");
    // AC-1
    assert_eq!(seen[0].values("authorization"), [format!("Bearer {token}")]);
    // AC-2
    assert_eq!(seen[0].values("chatgpt-account-id"), ["acct-1"]);
    assert_eq!(s.issuer.seen().len(), issuer_requests);
}

#[tokio::test]
async fn a_key_in_x_api_key_is_replaced_by_authorization() {
    let s = setup("").await;
    let token = sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;

    let path = "/p/codex/backend-api/codex/responses";
    let reply = s.post(path, &[("x-api-key", &s.key)]).await;

    assert_eq!(reply.status().as_u16(), 200);
    let seen = s.upstream.seen();
    assert_eq!(seen[0].values("authorization"), [format!("Bearer {token}")]);
    assert!(seen[0].values("x-api-key").is_empty());
}

#[tokio::test]
async fn a_zstd_body_arrives_as_it_was_sent() {
    let s = setup("").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    let body: Vec<u8> = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0xff, 0x10, 0x80];

    let reply = client()
        .post(s.gateway.url("/p/codex/backend-api/codex/responses"))
        .header("authorization", format!("Bearer {}", s.key))
        .header("content-encoding", "zstd")
        .body(body.clone())
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status().as_u16(), 200);
    let seen = s.upstream.seen();
    assert_eq!(seen[0].body, body);
    assert_eq!(seen[0].values("content-encoding"), ["zstd"]);
}

#[tokio::test]
async fn a_streamed_completed_event_is_recorded_with_its_tokens() {
    let s = setup("").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    let event = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":\
                 {\"model\":\"gpt-x\",\"usage\":{\"input_tokens\":500,\"output_tokens\":33}}}\n\n";
    s.upstream.enqueue(Canned::new(
        200,
        &[("content-type", "text/event-stream")],
        vec![event.as_bytes().to_vec()],
    ));

    let reply = s.responses().await;
    assert_eq!(reply.status().as_u16(), 200);
    reply.bytes().await.unwrap();

    let row = rows::only(&s.gateway).await;
    assert_eq!(row.tokens[0], Some(500));
    assert_eq!(row.tokens[1], Some(33));
}

#[tokio::test]
async fn paths_outside_the_codex_backend_are_refused_untouched() {
    let s = setup("").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    let bearer = format!("Bearer {}", s.key);

    // AC-6 and AC-7
    for path in [
        "/p/codex/backend-api/conversations",
        "/p/codex/backend-api/codex",
        "/p/codex/backend-api/codexes/x",
    ] {
        let reply = client()
            .get(s.gateway.url(path))
            .header("authorization", &bearer)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status().as_u16(), 403, "{path}");
    }

    assert!(s.upstream.seen().is_empty());
}

#[tokio::test]
async fn a_base_url_ending_in_backend_api_joins_the_callers_path() {
    let s = setup("/backend-api").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    let bearer = format!("Bearer {}", s.key);

    let reply = s
        .post("/p/codex/codex/responses", &[("authorization", &bearer)])
        .await;

    assert_eq!(reply.status().as_u16(), 200);
    let seen = s.upstream.seen();
    assert_eq!(seen[0].path_and_query, "/backend-api/codex/responses");
}

#[tokio::test]
async fn a_429_moves_on_to_the_next_account_with_its_id() {
    let s = setup("").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    let second = sign_in(&s.gateway, &s.issuer, "two", "acct-2").await;
    s.upstream
        .enqueue(Canned::new(429, &[("retry-after", "60")], vec![]));

    let reply = s.responses().await;

    assert_eq!(reply.status().as_u16(), 200);
    let seen = s.upstream.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].values("chatgpt-account-id"), ["acct-1"]);
    assert_eq!(seen[1].values("chatgpt-account-id"), ["acct-2"]);
    assert_eq!(
        seen[1].values("authorization"),
        [format!("Bearer {second}")]
    );
}

#[tokio::test]
async fn a_sign_in_under_a_bearer_provider_is_skipped_and_serves_again_after_the_reload_back() {
    let s = setup("").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;

    // AC-10
    reload(&s.gateway, &s.toml("", "bearer")).await;
    assert_eq!(s.responses().await.status().as_u16(), 503);
    assert!(s.upstream.seen().is_empty());
    let accounts = listed(&s.gateway).await;
    assert_eq!(accounts[0]["state"], "disabled");
    assert_eq!(accounts[0]["reason"], NOT_FITTING);
    assert!(s.gateway.store.list_accounts(None).await.unwrap()[0].enabled);

    // AC-13
    reload(&s.gateway, &s.toml("", "chatgpt")).await;
    assert_eq!(s.responses().await.status().as_u16(), 200);
    assert_eq!(s.upstream.seen().len(), 1);
    assert_eq!(listed(&s.gateway).await[0]["state"], "active");
}

#[tokio::test]
async fn an_api_key_account_under_a_chatgpt_provider_is_listed_as_not_fitting() {
    let issuer = FakeUpstream::start().await;
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&config(&issuer, &upstream, "", "bearer")).await;
    gateway.account("codex", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    let s = Setup {
        issuer,
        upstream,
        gateway,
        key,
    };

    reload(&s.gateway, &s.toml("", "chatgpt")).await;

    // AC-11
    assert_eq!(s.responses().await.status().as_u16(), 503);
    assert!(s.upstream.seen().is_empty());
    let accounts = listed(&s.gateway).await;
    assert_eq!(accounts[0]["state"], "disabled");
    assert_eq!(accounts[0]["reason"], NOT_FITTING);
    assert!(s.gateway.store.list_accounts(None).await.unwrap()[0].enabled);
    // And back.
    reload(&s.gateway, &s.toml("", "bearer")).await;
    let bearer = format!("Bearer {}", s.key);
    let reply = s
        .post(
            "/p/codex/backend-api/codex/responses",
            &[("authorization", &bearer)],
        )
        .await;
    assert_eq!(reply.status().as_u16(), 200);
    assert_eq!(
        s.upstream.seen()[0].values("authorization"),
        ["Bearer sk-one"]
    );
}

#[tokio::test]
async fn a_misfit_whose_secret_cannot_be_opened_is_disabled_not_unreadable() {
    let issuer = FakeUpstream::start().await;
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&config(&issuer, &upstream, "", "chatgpt")).await;
    // Not sealed by this master key, and an API key account.
    gateway
        .db
        .add_account("codex", "one", b"not a sealed secret at all, no")
        .await;

    let accounts = listed(&gateway).await;

    // AC-12
    assert_eq!(accounts[0]["state"], "disabled", "{accounts:?}");
    assert_eq!(accounts[0]["reason"], NOT_FITTING);
}
