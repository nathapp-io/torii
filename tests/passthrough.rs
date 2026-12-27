mod common;
#[path = "passthrough/rejects.rs"]
mod rejects;
#[path = "passthrough/streaming.rs"]
mod streaming;

use common::{Canned, FakeUpstream, TestGateway, raw_request};
use rand::RngExt;

#[tokio::test]
async fn fake_upstream_returns_what_was_enqueued() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(Canned::new(
        418,
        &[("x-fake", "yes")],
        vec![b"ab".to_vec(), b"cd".to_vec()],
    ));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let url = format!("http://{}/x?y=1", upstream.addr);
    let reply = client.post(url).body("sent").send().await.unwrap();

    assert_eq!(reply.status().as_u16(), 418);
    assert_eq!(reply.headers()["x-fake"], "yes");
    assert_eq!(reply.bytes().await.unwrap(), "abcd");
    let seen = upstream.seen();
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path_and_query, "/x?y=1");
    assert_eq!(seen[0].body, b"sent");
}

/// A gateway with one provider, `prov`, one account and one key.
pub(crate) async fn setup(extra: &str) -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}/base/v1\"\n{extra}\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-real").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// The `user-agent` values the upstream saw for one request with `agent`.
async fn agent_seen(extra: &str, agent: Option<&str>) -> Vec<String> {
    let (upstream, gateway, key) = setup(extra).await;
    let mut request = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key);
    if let Some(agent) = agent {
        request = request.header("user-agent", agent);
    }
    assert_eq!(request.send().await.unwrap().status(), 200);
    let seen = upstream.seen();
    seen[0]
        .values("user-agent")
        .into_iter()
        .map(String::from)
        .collect()
}

const AGENT: &str = "user_agent = \"torii-test/1.0 (a b)\"";

#[tokio::test]
async fn configured_user_agent_replaces_the_callers() {
    let seen = agent_seen(AGENT, Some("caller/9")).await;

    assert_eq!(seen, ["torii-test/1.0 (a b)"]);
}

#[tokio::test]
async fn configured_user_agent_is_added_when_the_caller_sent_none() {
    let seen = agent_seen(AGENT, None).await;

    assert_eq!(seen, ["torii-test/1.0 (a b)"]);
}

#[tokio::test]
async fn without_user_agent_setting_the_callers_is_forwarded() {
    assert_eq!(agent_seen("", Some("caller/9")).await, ["caller/9"]);
    assert!(agent_seen("", None).await.is_empty());
}

/// The check for gateway keys is about what the caller sent, not the config.
#[tokio::test]
async fn a_configured_user_agent_naming_torii_is_not_taken_for_a_key() {
    let seen = agent_seen("user_agent = \"torii_gateway/1\"", None).await;

    assert_eq!(seen, ["torii_gateway/1"]);
}

fn random(len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    rand::rng().fill(bytes.as_mut_slice());
    bytes
}

#[tokio::test]
async fn forwards_body_and_reply_byte_for_byte() {
    let (upstream, gateway, key) = setup("").await;
    let sent = random(300 * 1024);
    let chunks = vec![random(70_000), random(1), random(5_000)];
    upstream.enqueue(Canned::new(200, &[], chunks.clone()));

    let reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .body(sent.clone())
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status(), 200);
    assert_eq!(reply.bytes().await.unwrap(), chunks.concat());
    let seen = upstream.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].body, sent);
    assert_eq!(seen[0].values("content-length"), [sent.len().to_string()]);
    assert!(seen[0].values("transfer-encoding").is_empty());
}

#[tokio::test]
async fn forwards_a_chunked_upload_of_unknown_length_byte_for_byte() {
    let (upstream, gateway, key) = setup("").await;
    let sent = random(300 * 1024);
    let parts: Vec<std::io::Result<Vec<u8>>> =
        sent.chunks(7_000).map(|part| Ok(part.to_vec())).collect();

    let reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .body(reqwest::Body::wrap_stream(futures_util::stream::iter(
            parts,
        )))
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status(), 200);
    let seen = upstream.seen();
    assert_eq!(seen[0].body, sent);
    assert_eq!(seen[0].values("transfer-encoding"), ["chunked"]);
    assert!(seen[0].values("content-length").is_empty());
}

#[tokio::test]
async fn swaps_gateway_key_for_account_secret_in_mirrored_header() {
    let (upstream, gateway, key) = setup("").await;

    let reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status(), 200);
    let seen = upstream.seen();
    assert_eq!(seen[0].values("x-api-key"), ["sk-real"]);
    assert!(seen[0].values("authorization").is_empty());
    assert_eq!(seen[0].values("accept-encoding"), ["identity"]);
    assert!(seen[0].headers.iter().all(|(_, v)| !v.contains("torii_")));
}

#[tokio::test]
async fn a_declared_empty_body_stays_declared() {
    let (upstream, gateway, key) = setup("").await;
    let headers = [("x-api-key", key.as_str()), ("content-length", "0")];

    let (status, _) = raw_request(&gateway.base, "/p/prov/models", &headers).await;

    assert_eq!(status, 200);
    assert_eq!(upstream.seen()[0].values("content-length"), ["0"]);
}

#[tokio::test]
async fn caller_cannot_supply_the_configured_credential_header() {
    for auth in ["header:x-custom-key", "none"] {
        let (upstream, gateway, key) = setup(&format!("auth = \"{auth}\"")).await;

        client()
            .get(gateway.url("/p/prov/models"))
            .bearer_auth(&key)
            .header("x-custom-key", "forged")
            .send()
            .await
            .unwrap();

        let seen = upstream.seen();
        assert!(seen[0].values("authorization").is_empty(), "{auth}");
        if auth == "none" {
            // Nothing is configured to be replaced, so it is an ordinary header.
            assert_eq!(seen[0].values("x-custom-key"), ["forged"]);
        } else {
            assert_eq!(seen[0].values("x-custom-key"), ["sk-real"]);
        }
    }
}

#[tokio::test]
async fn keeps_provider_headers_and_repeats() {
    let (upstream, gateway, key) = setup("").await;

    client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .header("anthropic-beta", "a,b")
        .header("anthropic-version", "v")
        .header("x-multi", "first")
        .header("x-multi", "second")
        .send()
        .await
        .unwrap();

    let seen = upstream.seen();
    assert_eq!(seen[0].values("anthropic-beta"), ["a,b"]);
    assert_eq!(seen[0].values("anthropic-version"), ["v"]);
    assert_eq!(seen[0].values("x-multi"), ["first", "second"]);
}

#[tokio::test]
async fn strips_tag_and_hop_by_hop() {
    let (upstream, gateway, key) = setup("").await;
    let headers = [
        ("x-api-key", key.as_str()),
        ("x-torii-tag", "project-x"),
        ("connection", "x-private"),
        ("x-private", "1"),
        ("te", "trailers"),
        ("keep-alive", "timeout=5"),
        ("proxy-authorization", "Basic abc"),
        ("x-kept", "yes"),
    ];

    let (status, _) = raw_request(&gateway.base, "/p/prov/models", &headers).await;

    assert_eq!(status, 200);
    let seen = upstream.seen();
    let gone = [
        "x-torii-tag",
        "connection",
        "x-private",
        "te",
        "keep-alive",
        "proxy-authorization",
    ];
    for name in gone {
        assert!(seen[0].values(name).is_empty(), "{name}");
    }
    assert_eq!(seen[0].values("x-kept"), ["yes"]);
    // A request without a body must not gain one on the way through.
    assert!(seen[0].values("transfer-encoding").is_empty());
    assert_ne!(seen[0].values("host"), [&gateway.base[7..]]);
}

#[tokio::test]
async fn preserves_method_path_and_query() {
    let (upstream, gateway, key) = setup("").await;

    client()
        .get(gateway.url("/p/prov/models?limit=5&after=a%2Fb"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    client()
        .delete(gateway.url("/p/prov/files/f:1/"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();

    let seen = upstream.seen();
    assert_eq!(seen[0].method, "GET");
    assert_eq!(
        seen[0].path_and_query,
        "/base/v1/models?limit=5&after=a%2Fb"
    );
    assert_eq!(seen[1].method, "DELETE");
    assert_eq!(seen[1].path_and_query, "/base/v1/files/f:1/");
}

#[tokio::test]
async fn compressed_reply_is_forwarded_as_is() {
    let (upstream, gateway, key) = setup("").await;
    // The bytes of `gzip -n` over "hi\n".
    let gzip = vec![
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xcb, 0xc8, 0xe4, 0x02, 0x00,
        0x7a, 0x7a, 0x6f, 0xed, 0x03, 0x00, 0x00, 0x00,
    ];
    upstream.enqueue(Canned::new(
        200,
        &[("content-encoding", "gzip")],
        vec![gzip.clone()],
    ));

    let reply = client()
        .get(gateway.url("/p/prov/models"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.headers()["content-encoding"], "gzip");
    assert_eq!(reply.bytes().await.unwrap(), gzip);
}

#[tokio::test]
async fn upstream_error_status_and_body_pass_through() {
    let (upstream, gateway, key) = setup("").await;
    let body = br#"{"error": {"message" :  "teapot"}}"#.to_vec();
    let headers = [
        ("content-type", "application/json"),
        ("retry-after", "7"),
        ("set-cookie", "a=1"),
        ("set-cookie", "b=2"),
        ("proxy-authenticate", "Basic"),
        ("connection", "x-hop"),
        ("x-hop", "1"),
    ];
    upstream.enqueue(Canned::new(418, &headers, vec![body.clone()]));

    let reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status(), 418);
    assert_eq!(reply.headers()["content-type"], "application/json");
    assert_eq!(reply.headers()["retry-after"], "7");
    let cookies: Vec<_> = reply.headers().get_all("set-cookie").iter().collect();
    assert_eq!(cookies, ["a=1", "b=2"]);
    assert!(!reply.headers().contains_key("proxy-authenticate"));
    assert!(!reply.headers().contains_key("x-hop"));
    assert_eq!(reply.bytes().await.unwrap(), body);
}

#[tokio::test]
async fn redirects_are_returned_not_followed() {
    let (upstream, gateway, key) = setup("").await;
    let location = format!("http://{}/elsewhere", upstream.addr);
    upstream.enqueue(Canned::new(307, &[("location", &location)], vec![]));

    let caller = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let reply = caller
        .get(gateway.url("/p/prov/models"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status(), 307);
    assert_eq!(reply.headers()["location"], location.as_str());
    assert_eq!(upstream.seen().len(), 1);
}
