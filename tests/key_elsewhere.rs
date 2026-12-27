//! A gateway key is accepted in the key headers only.

mod common;

use common::{Canned, FakeUpstream, TestGateway};

async fn gateway() -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let toml = format!("[providers.prov]\nbase_url = \"http://{}\"", upstream.addr);
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-real").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test]
async fn a_gateway_key_in_another_header_is_refused() {
    let (upstream, gateway, key) = gateway().await;

    for (name, value) in [("cookie", "k=torii_abc"), ("x-extra", "torii_abc")] {
        let reply = client()
            .post(gateway.url("/p/prov/v1/messages"))
            .header("x-api-key", &key)
            .header("x-harmless", "1")
            .header(name, value)
            .send()
            .await
            .unwrap();

        assert_eq!(reply.status(), 400, "{name}");
        let body = reply.text().await.unwrap();
        assert!(body.contains("gateway_bad_request"), "{body}");
        let message = "gateway keys are not accepted outside the key header";
        assert!(body.contains(message), "{body}");
    }
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn headers_that_are_stripped_may_hold_a_gateway_key() {
    let (upstream, gateway, key) = gateway().await;
    upstream.enqueue(Canned::new(200, &[], vec![b"ok".to_vec()]));

    let reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .header("authorization", "Bearer torii_other")
        .header("x-goog-api-key", "torii_third")
        .header("x-torii-tag", "torii_tag")
        .send()
        .await
        .unwrap();

    // The first `torii_` value is the key: give the real one that place.
    assert_eq!(reply.status(), 401);
    let reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("authorization", format!("Bearer {key}"))
        .header("x-api-key", "torii_other")
        .header("x-goog-api-key", "torii_third")
        .header("x-torii-tag", "torii_tag")
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    let seen = upstream.seen();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].headers.iter().all(|(_, v)| !v.contains("torii_")));
}
