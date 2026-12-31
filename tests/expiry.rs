//! A gateway key that works until a time.

mod common;

use std::time::Duration;

use common::{Canned, FakeUpstream, TestGateway};
use torii::clock::Clock;
use torii::store::KeyChange;

const HOUR: Duration = Duration::from_secs(3600);

async fn setup() -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

/// The key of id 1 works for `more` from now.
async fn expire_in(gateway: &TestGateway, more: Duration) {
    let change = KeyChange {
        expires: Some(Some(gateway.clock.now() + more)),
        ..KeyChange::default()
    };
    gateway.store.edit_key(1, change).await.unwrap();
}

fn post(gateway: &TestGateway, key: &str) -> reqwest::RequestBuilder {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = gateway.url("/p/prov/v1/messages");
    client.post(url).header("x-api-key", key).body("{}")
}

async fn answer(gateway: &TestGateway, key: &str) -> (u16, String) {
    let reply = post(gateway, key).send().await.unwrap();
    (reply.status().as_u16(), reply.text().await.unwrap())
}

#[tokio::test]
async fn a_key_works_up_to_its_expiry_and_not_at_it() {
    let (upstream, gateway, key) = setup().await;
    expire_in(&gateway, HOUR).await;

    gateway.clock.advance(HOUR - Duration::from_secs(1));
    assert_eq!(answer(&gateway, &key).await.0, 200);
    gateway.clock.advance(Duration::from_secs(1));
    let expired = answer(&gateway, &key).await;
    let unknown = answer(&gateway, &format!("torii_{}", "a".repeat(43))).await;

    assert_eq!(expired.0, 401);
    // The caller learns nothing of a key that was good once.
    assert_eq!(expired, unknown);
    assert_eq!(upstream.seen().len(), 1);
}

#[tokio::test]
async fn a_later_expiry_lets_the_key_in_again() {
    let (_upstream, gateway, key) = setup().await;
    expire_in(&gateway, HOUR).await;
    gateway.clock.advance(2 * HOUR);
    assert_eq!(answer(&gateway, &key).await.0, 401);

    expire_in(&gateway, HOUR).await;

    assert_eq!(answer(&gateway, &key).await.0, 200);
}

#[tokio::test]
async fn a_reply_under_way_goes_on_past_the_expiry() {
    let (upstream, gateway, key) = setup().await;
    expire_in(&gateway, HOUR).await;
    let parts = vec![b"one".to_vec(), b"two".to_vec()];
    let resume = upstream.enqueue_paused(Canned::new(200, &[], parts));
    let reply = post(&gateway, &key).send().await.unwrap();

    gateway.clock.advance(2 * HOUR);
    assert_eq!(answer(&gateway, &key).await.0, 401);
    resume.send(()).unwrap();

    assert_eq!(reply.bytes().await.unwrap(), "onetwo");
}
