use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use url::Url;

use super::*;
use crate::clock::ManualClock;
use crate::testupstream::{Canned, FakeUpstream};

const NOW: u64 = 1_000_000;

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(UNIX_EPOCH + Duration::from_secs(NOW)))
}

fn jwt(claims: &str) -> String {
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims))
}

fn with_account() -> String {
    jwt(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct-1"}}"#)
}

fn reply(status: u16, body: &str) -> Canned {
    Canned::new(status, &[], vec![body.as_bytes().to_vec()])
}

struct Setup {
    up: FakeUpstream,
    http: reqwest::Client,
    base: Url,
}

impl Setup {
    async fn new() -> Self {
        let up = FakeUpstream::start().await;
        let base = Url::parse(&format!("http://{}", up.addr)).unwrap();
        Setup {
            up,
            http: crate::http_client().unwrap(),
            base,
        }
    }

    fn issuer(&self) -> Issuer<'_> {
        Issuer {
            http: &self.http,
            base: &self.base,
            client_id: "client-x",
        }
    }
}

fn code() -> DeviceCode {
    DeviceCode {
        device_auth_id: "dev-1".into(),
        user_code: "UC-1".into(),
        interval: Duration::from_secs(5),
        verification_url: String::new(),
    }
}

fn authorized() -> Authorized {
    Authorized {
        authorization_code: "auth-code".into(),
        code_verifier: "verifier-1".into(),
    }
}

fn tokens() -> ChatGptTokens {
    ChatGptTokens {
        access_token: "old-access".into(),
        refresh_token: "old-refresh".into(),
        account_id: "acct-kept".into(),
        expires_at: 1,
        obtained_at: 0,
    }
}

#[tokio::test]
async fn start_posts_the_client_id_as_json() {
    let s = Setup::new().await;
    s.up.enqueue(reply(
        200,
        r#"{"device_auth_id":"d","user_code":"u","interval":5}"#,
    ));

    let started = s.issuer().start().await.unwrap();

    let seen = &s.up.seen()[0];
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path_and_query, "/api/accounts/deviceauth/usercode");
    let body: serde_json::Value = serde_json::from_slice(&seen.body).unwrap();
    assert_eq!(body["client_id"], "client-x");
    assert_eq!(
        started.verification_url,
        format!("{}/codex/device", s.base.as_str().trim_end_matches('/'))
    );
}

#[tokio::test]
async fn the_interval_may_be_a_string_or_a_number() {
    let s = Setup::new().await;
    s.up.enqueue(reply(
        200,
        r#"{"device_auth_id":"d","usercode":"u","interval":"7"}"#,
    ));
    s.up.enqueue(reply(
        200,
        r#"{"device_auth_id":"d","user_code":"u","interval":7}"#,
    ));
    s.up.enqueue(reply(200, r#"{"device_auth_id":"d","user_code":"u"}"#));

    let text = s.issuer().start().await.unwrap();
    let number = s.issuer().start().await.unwrap();
    let absent = s.issuer().start().await.unwrap();

    assert_eq!(text.interval, Duration::from_secs(7));
    assert_eq!(number.interval, Duration::from_secs(7));
    assert_eq!(absent.interval, Duration::from_secs(5));
}

#[tokio::test]
async fn a_poll_that_gets_403_or_404_is_pending() {
    let s = Setup::new().await;
    s.up.enqueue(reply(403, ""));
    s.up.enqueue(reply(404, ""));

    for _ in 0..2 {
        let poll = s
            .issuer()
            .poll(&code(), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(matches!(poll, Poll::Pending(d) if d == Duration::from_secs(5)));
    }
}

#[tokio::test]
async fn slow_down_is_pending_with_a_longer_interval() {
    let s = Setup::new().await;
    s.up.enqueue(reply(400, r#"{"error":"slow_down"}"#));
    s.up.enqueue(reply(400, r#"{"error":{"code":"slow_down"}}"#));
    s.up.enqueue(reply(403, r#"{"error":"slow_down"}"#));
    s.up.enqueue(reply(404, r#"{"error":"slow_down"}"#));
    s.up.enqueue(reply(400, r#"{"error":"access_denied"}"#));

    for _ in 0..4 {
        let poll = s
            .issuer()
            .poll(&code(), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(matches!(poll, Poll::Pending(d) if d == Duration::from_secs(10)));
    }
    let denied = s.issuer().poll(&code(), Duration::from_secs(5)).await;
    let message = denied.err().unwrap().to_string();
    assert!(
        message.contains("poll") && message.contains("400"),
        "{message}"
    );
    assert!(!message.contains("access_denied"));
}

#[tokio::test]
async fn a_poll_that_succeeds_brings_the_code_and_verifier() {
    let s = Setup::new().await;
    s.up.enqueue(reply(
        200,
        r#"{"authorization_code":"c","code_verifier":"v"}"#,
    ));

    let poll = s
        .issuer()
        .poll(&code(), Duration::from_secs(5))
        .await
        .unwrap();

    let Poll::Ready(got) = poll else {
        panic!("not ready")
    };
    assert_eq!(
        (got.authorization_code.as_str(), got.code_verifier.as_str()),
        ("c", "v")
    );
    let body: serde_json::Value = serde_json::from_slice(&s.up.seen()[0].body).unwrap();
    assert_eq!(body["device_auth_id"], "dev-1");
    assert_eq!(body["user_code"], "UC-1");
}

#[tokio::test]
async fn the_exchange_sends_the_callback_and_the_verifier() {
    let s = Setup::new().await;
    let access = with_account();
    s.up.enqueue(reply(
        200,
        &format!(r#"{{"access_token":"{access}","refresh_token":"r1","expires_in":60}}"#),
    ));

    let got = s.issuer().exchange(&authorized(), &*clock()).await.unwrap();

    let seen = &s.up.seen()[0];
    assert_eq!(seen.path_and_query, "/oauth/token");
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&seen.body)
        .into_owned()
        .collect();
    let field = |name: &str| form.iter().find(|(n, _)| n == name).unwrap().1.clone();
    assert_eq!(field("grant_type"), "authorization_code");
    assert_eq!(field("client_id"), "client-x");
    assert_eq!(field("code"), "auth-code");
    assert_eq!(field("code_verifier"), "verifier-1");
    assert_eq!(
        field("redirect_uri"),
        format!(
            "{}/deviceauth/callback",
            s.base.as_str().trim_end_matches('/')
        )
    );
    assert_eq!(got.account_id, "acct-1");
    assert_eq!(got.expires_at, NOW as i64 + 60);
    assert_eq!(got.obtained_at, NOW as i64);
}

#[tokio::test]
async fn an_access_token_without_an_account_fails_without_naming_it() {
    let s = Setup::new().await;
    let access = jwt("{}");
    s.up.enqueue(reply(
        200,
        &format!(r#"{{"access_token":"{access}","refresh_token":"r1"}}"#),
    ));

    let error = s
        .issuer()
        .exchange(&authorized(), &*clock())
        .await
        .err()
        .unwrap();

    let message = error.to_string();
    assert!(!message.contains(&access));
    assert!(!message.contains("r1"));
    assert!(matches!(error, IssuerError::NoAccount));
}

#[tokio::test]
async fn a_refresh_without_a_new_refresh_token_keeps_the_sent_one() {
    let s = Setup::new().await;
    s.up.enqueue(reply(
        200,
        r#"{"access_token":"new-access","expires_in":100}"#,
    ));

    let Refresh::Renewed(got) = s.issuer().refresh(&tokens(), &*clock()).await else {
        panic!("not renewed")
    };

    assert_eq!(got.refresh_token, "old-refresh");
    assert_eq!(got.access_token, "new-access");
    assert_eq!(got.account_id, "acct-kept");
    let seen = &s.up.seen()[0];
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&seen.body)
        .into_owned()
        .collect();
    assert!(form.contains(&("grant_type".into(), "refresh_token".into())));
    assert!(form.contains(&("refresh_token".into(), "old-refresh".into())));
}

#[tokio::test]
async fn a_refresh_may_bring_a_new_refresh_token() {
    let s = Setup::new().await;
    s.up.enqueue(reply(
        200,
        r#"{"access_token":"a","refresh_token":"newer"}"#,
    ));

    let Refresh::Renewed(got) = s.issuer().refresh(&tokens(), &*clock()).await else {
        panic!("not renewed")
    };

    assert_eq!(got.refresh_token, "newer");
}

async fn refresh_after(status: u16, body: &str) -> Refresh {
    let s = Setup::new().await;
    s.up.enqueue(reply(status, body));
    s.issuer().refresh(&tokens(), &*clock()).await
}

#[tokio::test]
async fn refusals_for_good_end_the_sign_in() {
    for (status, body) in [
        (401, ""),
        (401, r#"{"error":"token_expired"}"#),
        (401, r#"{"error":{"code":"anything"}}"#),
        (400, r#"{"error":"refresh_token_reused"}"#),
        (400, r#"{"error":{"code":"refresh_token_reused"}}"#),
        (400, r#"{"error":"invalid_grant"}"#),
    ] {
        let got = refresh_after(status, body).await;
        assert!(matches!(got, Refresh::Ended), "{status} {body}");
    }
}

#[tokio::test]
async fn other_trouble_fails_for_now() {
    for (status, body) in [
        (401, r#"{"error":"invalid_client"}"#),
        (400, r#"{"error":"invalid_request"}"#),
        (503, ""),
        (200, "not json"),
    ] {
        let got = refresh_after(status, body).await;
        assert!(matches!(got, Refresh::Failed), "{status} {body}");
    }
}

#[tokio::test]
async fn a_refresh_to_an_issuer_that_never_answers_fails_for_now_in_time() {
    let s = Setup::new().await;
    s.up.enqueue_stalled(reply(200, "{}"), Duration::from_secs(120));
    let begun = std::time::Instant::now();

    let got = s.issuer().refresh(&tokens(), &*clock()).await;

    assert!(matches!(got, Refresh::Failed));
    assert!(begun.elapsed() < Duration::from_secs(25));
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let s = Setup::new().await;
    let elsewhere = FakeUpstream::start().await;
    s.up.enqueue(Canned::new(
        302,
        &[("location", &format!("http://{}/x", elsewhere.addr))],
        vec![],
    ));

    let error = s.issuer().start().await.err().unwrap();

    assert!(error.to_string().contains("302"));
    assert!(elsewhere.seen().is_empty());
}

#[test]
fn paths_join_with_one_slash_and_keep_the_base_path() {
    for base in ["https://i.example.test/p", "https://i.example.test/p/"] {
        let url = Url::parse(base).unwrap();
        assert_eq!(
            join(&url, "/oauth/token"),
            "https://i.example.test/p/oauth/token"
        );
    }
    let root = Url::parse("https://i.example.test/").unwrap();
    assert_eq!(
        join(&root, "/oauth/token"),
        "https://i.example.test/oauth/token"
    );
}

#[tokio::test]
async fn slow_down_at_the_largest_interval_does_not_overflow() {
    let s = Setup::new().await;
    s.up.enqueue(reply(400, r#"{"error":"slow_down"}"#));

    let poll = s.issuer().poll(&code(), Duration::MAX).await.unwrap();

    assert!(matches!(poll, Poll::Pending(d) if d == Duration::MAX));
}
