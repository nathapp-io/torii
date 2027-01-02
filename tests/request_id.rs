//! The id of a request: on its reply, and with the provider's own in the ledger.

mod common;

use std::time::Duration;

use common::{Canned, FakeUpstream, TestGateway, torii};
use serde_json::Value;

const ID: &str = "x-torii-request-id";

async fn setup() -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let address = upstream.addr;
    let gateway = TestGateway::start(&format!(
        "[providers.prov]\nbase_url = \"http://{address}/v1\"\n"
    ))
    .await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

/// A request with these headers beside the key, read to its end.
async fn call(
    gateway: &TestGateway,
    path: &str,
    key: &str,
    headers: &[(&str, &str)],
) -> (u16, reqwest::header::HeaderMap) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.post(gateway.url(path)).header("x-api-key", key);
    let request = headers.iter().fold(request, |request, (name, value)| {
        request.header(*name, *value)
    });
    let reply = request.body("{}").send().await.unwrap();
    let found = (reply.status().as_u16(), reply.headers().clone());
    reply.bytes().await.unwrap();
    found
}

/// The one id of the reply.
fn id(headers: &reqwest::header::HeaderMap) -> String {
    let ids: Vec<_> = headers.get_all(ID).iter().collect();
    assert_eq!(ids.len(), 1, "{headers:?}");
    let id = ids[0].to_str().unwrap().to_string();
    assert_eq!(id.len(), 32, "{id}");
    assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()), "{id}");
    id
}

/// What `torii requests` with these words answers: its code, stdout, stderr.
async fn requests(gateway: &TestGateway, words: &[&str]) -> (Option<i32>, String, String) {
    assert!(gateway.store.flush(Duration::from_secs(20)).await);
    let mut command = tokio::process::Command::from(torii(gateway.home.path()));
    let output = command.arg("requests").args(words).output().await.unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        output.status.code(),
        text(output.stdout),
        text(output.stderr),
    )
}

/// The one request with the id.
async fn stored(gateway: &TestGateway, id: &str) -> Value {
    let (code, stdout, stderr) = requests(gateway, &["--id", id, "--json"]).await;
    assert_eq!(code, Some(0), "{stderr}");
    let mut found: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(found.len(), 1, "{stdout}");
    found.remove(0)
}

#[tokio::test]
async fn a_reply_names_the_request_and_the_name_finds_it() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(200, &[("x-request-id", "up-1")], vec![]));
    upstream.enqueue(Canned::new(400, &[("request-id", "up-2")], vec![]));
    upstream.enqueue(Canned::new(200, &[], vec![]));

    let (_, first) = call(&gateway, "/p/prov/messages", &key, &[]).await;
    let (_, second) = call(&gateway, "/p/prov/messages", &key, &[]).await;
    let (_, third) = call(&gateway, "/p/prov/messages", &key, &[]).await;

    // The provider's own goes on to the caller as before.
    assert_eq!(first["x-request-id"], "up-1");
    assert_eq!(second["request-id"], "up-2");
    let cases = [
        (&first, 200, Value::from("up-1")),
        (&second, 400, Value::from("up-2")),
        (&third, 200, Value::Null),
    ];
    for (headers, status, provider) in cases {
        let found = stored(&gateway, &id(headers)).await;
        assert_eq!(found["id"], id(headers));
        assert_eq!(found["status"], status);
        assert_eq!(found["provider_request_id"], provider);
    }
    let (_, table, _) = requests(&gateway, &["--id", &id(&first)]).await;
    assert_eq!(table.lines().count(), 2, "{table}");
    for shown in [id(&first).as_str(), "up-1", "PROVIDER_ID"] {
        assert!(table.contains(shown), "{shown}: {table}");
    }
}

#[tokio::test]
async fn a_request_that_torii_refuses_has_an_id_too() {
    let (upstream, gateway, key) = setup().await;
    let cases = [
        ("/p/prov/messages", "torii_wrong", 401),
        ("/p/absent/messages", key.as_str(), 404),
    ];

    let mut ids = Vec::new();
    for (path, key, status) in cases {
        let (got, headers) = call(&gateway, path, key, &[]).await;
        assert_eq!(got, status, "{path}");
        ids.push(id(&headers));
    }

    assert_ne!(ids[0], ids[1]);
    assert!(upstream.seen().is_empty());
    let (code, stdout, _) = requests(&gateway, &["--id", &ids[1]]).await;
    assert_eq!(code, Some(0));
    assert!(stdout.contains("only in its log"), "{stdout}");
}

/// Cloudflare's id, for a provider behind it that gives none of its own.
#[tokio::test]
async fn cloudflares_id_is_kept_where_the_provider_gives_none() {
    let (upstream, gateway, key) = setup().await;
    let both = [("cf-ray", "ray-1"), ("x-request-id", "up-1")];
    upstream.enqueue(Canned::new(200, &both[..1], vec![]));
    upstream.enqueue(Canned::new(200, &both, vec![]));

    for expected in ["ray-1", "up-1"] {
        let (_, headers) = call(&gateway, "/p/prov/messages", &key, &[]).await;
        let found = stored(&gateway, &id(&headers)).await;
        assert_eq!(found["provider_request_id"], expected);
        assert_eq!(headers["cf-ray"], "ray-1");
    }
}

/// No account answered, but the request was sent.
#[tokio::test]
async fn a_request_that_got_no_reply_is_found_by_its_id() {
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        common::CLOSED_PORT
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;

    let (status, headers) = call(&gateway, "/p/prov/messages", &key, &[]).await;

    assert_eq!(status, 502);
    let found = stored(&gateway, &id(&headers)).await;
    assert_eq!(found["status"], 502);
    assert_eq!(found["provider_request_id"], Value::Null);
}

#[tokio::test]
async fn the_id_is_toriis_own_whatever_the_caller_or_provider_sends() {
    let (upstream, gateway, key) = setup().await;
    // As a torii behind this one answers.
    let inner = [(ID, "inner"), ("x-request-id", "further")];
    upstream.enqueue(Canned::new(200, &inner, vec![]));

    let sent = [(ID, "callers")];
    let (_, headers) = call(&gateway, "/p/prov/messages", &key, &sent).await;

    let found = stored(&gateway, &id(&headers)).await;
    assert_eq!(found["provider_request_id"], "inner");
    assert!(upstream.seen()[0].values(ID).is_empty());
}

#[tokio::test]
async fn a_providers_id_is_kept_short_and_never_with_a_key_in_it() {
    let (upstream, gateway, key) = setup().await;
    let long = "x".repeat(300);
    upstream.enqueue(Canned::new(200, &[("x-request-id", &long)], vec![]));
    upstream.enqueue(Canned::new(200, &[("x-request-id", &key)], vec![]));

    let both = [("x-request-id", ""), ("request-id", "up-3")];
    upstream.enqueue(Canned::new(200, &both, vec![]));

    let (_, first) = call(&gateway, "/p/prov/messages", &key, &[]).await;
    let (_, second) = call(&gateway, "/p/prov/messages", &key, &[]).await;
    let (_, third) = call(&gateway, "/p/prov/messages", &key, &[]).await;

    // One that cannot be kept does not hide the next.
    let next = stored(&gateway, &id(&third)).await;
    assert_eq!(next["provider_request_id"], "up-3");
    let kept = stored(&gateway, &id(&first)).await;
    assert_eq!(kept["provider_request_id"], "x".repeat(128));
    let refused = stored(&gateway, &id(&second)).await;
    assert_eq!(refused["provider_request_id"], Value::Null);
}

#[tokio::test]
async fn an_id_finds_a_request_however_old_and_goes_with_nothing_else() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(200, &[], vec![]));
    let (_, headers) = call(&gateway, "/p/prov/messages", &key, &[]).await;
    let id = id(&headers);
    gateway.clock.advance(Duration::from_secs(200 * 24 * 3600));

    assert_eq!(stored(&gateway, &id).await["id"], id.as_str());

    for other in [&["--failed"][..], &["--key", "1"], &["--since", "2d"]] {
        let (code, _, stderr) = requests(&gateway, &[&["--id", &id], other].concat()).await;
        assert_eq!(code, Some(2), "{other:?}: {stderr}");
    }
    let unknown = "0".repeat(32);
    let (code, stdout, _) = requests(&gateway, &["--id", &unknown]).await;
    assert_eq!(code, Some(0));
    assert!(stdout.contains("no request with that id"), "{stdout}");
    // Pasted where an id belongs.
    for wrong in ["torii_marker.x", "marker marker", ""] {
        let (code, _, stderr) = requests(&gateway, &["--id", wrong]).await;
        assert_eq!(code, Some(1), "{stderr}");
        assert!(stderr.contains("`id` (--id)"), "{stderr}");
        assert!(!stderr.contains("marker"), "{stderr}");
    }
}
