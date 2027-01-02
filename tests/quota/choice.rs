//! Which account a request goes to, by how full the provider says each is.

use common::{Canned, FakeUpstream, TestGateway};
use torii::config::Config;
use torii::quota::Asking;

use super::{common, listed, setup, toml, usage};

const REPLY: &str = r#"{"model":"m","usage":{"input_tokens":1,"output_tokens":1}}"#;

/// Sends a request of the key and returns the secret it went out with.
async fn sent_with(upstream: &FakeUpstream, gateway: &TestGateway, key: &str) -> String {
    upstream.enqueue(Canned::new(200, &[], vec![REPLY.as_bytes().to_vec()]));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let reply = client
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", key)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    reply.bytes().await.unwrap();
    let seen = upstream.seen();
    let last = seen.last().unwrap();
    assert_eq!(last.path_and_query, "/api/v1/messages");
    last.values("authorization")[0].to_string()
}

/// Asks the provider how full `one` and `two` are.
async fn told(upstream: &FakeUpstream, gateway: &TestGateway, one: u32, two: u32) {
    upstream.enqueue(usage(one));
    upstream.enqueue(usage(two));
    Asking::default().round(&gateway.state).await;
}

#[tokio::test]
async fn a_full_account_is_listed_as_full_and_tried_after_the_other() {
    let (upstream, gateway) = setup(&["one", "two"]).await;
    told(&upstream, &gateway, 100, 30).await;

    let status = listed(&gateway).await;
    let key = gateway.key("caller").await;
    let secret = sent_with(&upstream, &gateway, &key).await;

    let of = |at: usize, field: &str| status[at][field].as_str().map(String::from);
    assert_eq!(of(0, "state").unwrap(), "full");
    assert_eq!(of(0, "until").unwrap(), "2027-01-15T13:00:00Z");
    assert_eq!(of(0, "reason").unwrap(), "5h limit");
    assert_eq!(of(1, "state").unwrap(), "active");
    assert_eq!(of(1, "until"), None);
    assert_eq!(secret, "Bearer sk-two");
}

#[tokio::test]
async fn a_full_account_still_answers_when_it_is_the_only_one() {
    let (upstream, gateway) = setup(&["one"]).await;
    upstream.enqueue(usage(100));
    Asking::default().round(&gateway.state).await;

    let key = gateway.key("caller").await;
    assert_eq!(sent_with(&upstream, &gateway, &key).await, "Bearer sk-one");
}

#[tokio::test]
async fn the_first_account_is_used_unless_the_emptiest_is_asked_for() {
    let (upstream, gateway) = setup(&["one", "two"]).await;
    told(&upstream, &gateway, 50, 10).await;
    let key = gateway.key("caller").await;
    assert_eq!(sent_with(&upstream, &gateway, &key).await, "Bearer sk-one");

    let other = FakeUpstream::start().await;
    let config = format!("{}prefer = \"emptiest\"\n", toml(&other));
    let emptiest = TestGateway::start(&config).await;
    for name in ["one", "two"] {
        emptiest.account("prov", name, &format!("sk-{name}")).await;
    }
    let key = emptiest.key("caller").await;
    told(&other, &emptiest, 50, 10).await;
    assert_eq!(sent_with(&other, &emptiest, &key).await, "Bearer sk-two");
    // It stays there while the other is less than ten points emptier.
    told(&other, &emptiest, 50, 59).await;
    assert_eq!(sent_with(&other, &emptiest, &key).await, "Bearer sk-two");
    told(&other, &emptiest, 50, 60).await;
    assert_eq!(sent_with(&other, &emptiest, &key).await, "Bearer sk-one");
}

#[test]
fn the_emptiest_can_be_asked_for_only_where_it_can_be_known() {
    let provider = "[providers.prov]\nbase_url = \"https://example.com\"\nauth = \"bearer\"\n";
    let with = |more: &str| Config::parse(&format!("{provider}{more}"));

    assert!(with("prefer = \"order\"\n").is_ok());
    assert!(with("quota_path = \"usage\"\nprefer = \"emptiest\"\n").is_ok());
    for bad in ["prefer = \"emptiest\"\n", "prefer = \"fullest\"\n"] {
        let error = with(bad).expect_err(bad).to_string();
        assert!(error.contains("prefer"), "{error}");
    }
}
