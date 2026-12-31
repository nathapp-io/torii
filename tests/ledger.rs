//! What the ledger records about each request.

#[path = "ledger/billable.rs"]
mod billable;
mod common;
#[path = "ledger/outcomes.rs"]
mod outcomes;
#[path = "ledger/rows.rs"]
mod rows;

use std::time::Duration;

use common::{Canned, FakeUpstream, TestGateway};
use rows::{dump, only, rows, within_two_seconds};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PRICES: &str = r#"
[providers.prov.prices]
claude-x = { input = 1.0, output = 4.0, cache_read = 0.1, cache_write = 1.25 }
claude-asked = { input = 100.0, output = 100.0 }
m = { input = 1.0, output = 1.0 }
"#;

const MESSAGE_START: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-x\",\"usage\":",
    "{\"input_tokens\":12,\"cache_read_input_tokens\":900,",
    "\"cache_creation_input_tokens\":30,\"output_tokens\":1}}}\n\n",
);

const MESSAGE_DELTA: &str = concat!(
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":57}}\n\n",
);

const SSE: &[(&str, &str)] = &[("content-type", "text/event-stream")];

/// A gateway with one priced provider, one account `one` and one key.
pub(crate) async fn setup() -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n{PRICES}",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-marker").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// Sends a POST, reads the whole reply and returns its status.
pub(crate) async fn post(gateway: &TestGateway, key: &str, path: &str) -> u16 {
    let reply = client()
        .post(gateway.url(path))
        .header("x-api-key", key)
        .body("{\"model\":\"claude-asked\"}")
        .send()
        .await
        .unwrap();
    let status = reply.status().as_u16();
    reply.bytes().await.unwrap();
    status
}

pub(crate) async fn account_id(gateway: &TestGateway, name: &str) -> i64 {
    let accounts = gateway.store.list_accounts(None).await.unwrap();
    accounts.iter().find(|a| a.name == name).unwrap().id
}

fn stream(events: &[&str]) -> Canned {
    let chunks = events.iter().map(|e| e.as_bytes().to_vec()).collect();
    Canned::new(200, SSE, chunks)
}

#[tokio::test]
async fn records_a_streamed_anthropic_request() {
    let (upstream, gateway, key) = setup().await;
    let delay = Duration::from_millis(200);
    upstream.enqueue(stream(&[MESSAGE_START, MESSAGE_DELTA]).delayed(delay));

    let reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .header("x-torii-tag", "feat-x")
        .body("{\"model\":\"claude-asked\"}")
        .send()
        .await
        .unwrap();
    reply.bytes().await.unwrap();

    let row = only(&gateway).await;
    assert_eq!(row.at, 1_800_000_000_000);
    assert_eq!(row.key_id, gateway.store.list_keys().await.unwrap()[0].id);
    assert_eq!(row.tag.as_deref(), Some("feat-x"));
    assert_eq!(row.provider, "prov");
    assert_eq!(row.account_id, Some(account_id(&gateway, "one").await));
    assert_eq!(row.wire, "anthropic-messages");
    assert_eq!(row.model.as_deref(), Some("claude-x"));
    assert_eq!(row.status, 200);
    assert!(row.completed);
    assert!(row.latency_ms >= 200, "{}", row.latency_ms);
    assert_eq!(row.tokens, [Some(12), Some(57), Some(900), Some(30)]);
    let cost = row.cost_usd.unwrap();
    assert!((cost - 0.000_367_5).abs() < 1e-12, "{cost}");
}

#[tokio::test]
async fn records_unknown_usage_for_chat_stream_without_usage() {
    let (upstream, gateway, key) = setup().await;
    let chunk = "data: {\"model\":\"m\",\"choices\":[]}\n\ndata: [DONE]\n\n";
    upstream.enqueue(stream(&[chunk]));

    post(&gateway, &key, "/p/prov/v1/chat/completions").await;

    let row = only(&gateway).await;
    assert_eq!(row.wire, "openai-chat");
    assert_eq!(row.model.as_deref(), Some("m"));
    assert_eq!(row.tokens, [None; 4]);
    assert_eq!(row.cost_usd, None);
    assert!(row.completed);
}

/// `m` has a price, `unpriced` has none; what was billed goes before both.
#[tokio::test]
async fn records_what_the_provider_says_it_billed() {
    let (upstream, gateway, key) = setup().await;
    for model in ["m", "unpriced"] {
        let chunk = format!(
            "data: {{\"model\":\"{model}\",\"choices\":[],\"usage\":{{\"prompt_tokens\":14,\
             \"completion_tokens\":16,\"cost\":0.25,\"is_byok\":false}}}}\n\ndata: [DONE]\n\n"
        );
        upstream.enqueue(stream(&[&chunk]));
        post(&gateway, &key, "/p/prov/v1/chat/completions").await;
    }

    let costs: Vec<_> = rows(&gateway).await.iter().map(|r| r.cost_usd).collect();
    assert_eq!(costs, [Some(0.25), Some(0.25)]);
}

#[tokio::test]
async fn opaque_route_records_request_and_latency_only() {
    let (upstream, gateway, key) = setup().await;
    let body = b"{\"model\":\"claude-x\",\"usage\":{\"input_tokens\":1}}".to_vec();
    let parts = vec![body, b" ".to_vec()];
    upstream.enqueue(Canned::new(200, &[], parts).delayed(Duration::from_millis(100)));

    post(&gateway, &key, "/p/prov/t/x/v1/systemone").await;

    let row = only(&gateway).await;
    assert_eq!(row.wire, "opaque");
    assert_eq!(row.model, None);
    assert_eq!(row.tokens, [None; 4]);
    assert_eq!(row.cost_usd, None);
    assert_eq!(row.tag, None);
    assert!(row.latency_ms >= 100, "{}", row.latency_ms);
    assert!(row.completed);
}

/// Writes a request by hand, so the connection can be dropped at will.
async fn start_request(gateway: &TestGateway, key: &str) -> TcpStream {
    let address = gateway.base.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let head = format!(
        "POST /p/prov/v1/messages HTTP/1.1\r\nhost: {address}\r\nx-api-key: {key}\r\n\
         content-length: 2\r\n\r\n{{}}"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream
}

#[tokio::test]
async fn caller_disconnect_cancels_upstream_and_still_records() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue_hanging(stream(&[MESSAGE_START]));
    let mut caller = start_request(&gateway, &key).await;
    let mut received = Vec::new();
    let mut part = [0; 1024];
    while !String::from_utf8_lossy(&received).contains("output_tokens") {
        let read = caller.read(&mut part).await.unwrap();
        assert!(read > 0, "the gateway closed early");
        received.extend_from_slice(&part[..read]);
    }
    assert_eq!(upstream.abandoned(), 0);
    assert!(rows(&gateway).await.is_empty());

    drop(caller);

    within_two_seconds(async || upstream.abandoned() == 1 && !rows(&gateway).await.is_empty())
        .await;
    let row = only(&gateway).await;
    assert!(!row.completed);
    assert_eq!(row.status, 200);
    assert_eq!(row.account_id, Some(account_id(&gateway, "one").await));
    assert_eq!(row.tokens[0], Some(12));
}

#[tokio::test]
async fn caller_disconnect_before_the_reply_still_records() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue_stalled(stream(&[MESSAGE_START]), Duration::from_secs(30));
    let caller = start_request(&gateway, &key).await;
    within_two_seconds(async || !upstream.seen().is_empty()).await;

    drop(caller);

    within_two_seconds(async || !rows(&gateway).await.is_empty()).await;
    let row = only(&gateway).await;
    assert_eq!(row.status, 499);
    assert_eq!(row.account_id, None);
    assert!(!row.completed);
}

fn contains(values: &[Vec<u8>], needle: &str) -> bool {
    let needle = needle.as_bytes();
    values
        .iter()
        .any(|value| value.windows(needle.len()).any(|w| w == needle))
}

#[tokio::test]
async fn ledger_contains_no_body_text_or_secrets() {
    let (upstream, gateway, key) = setup().await;
    let answer = b"{\"model\":\"claude-x\",\"content\":\"ZZ-REPLY-MARKER\"}".to_vec();
    upstream.enqueue(Canned::new(200, &[], vec![answer]));
    // A caller's mistake: the key repeated as the tag of a second request.
    for tag in ["tag-proof", key.as_str()] {
        let reply = client()
            .post(gateway.url("/p/prov/v1/messages"))
            .header("x-api-key", &key)
            .header("x-torii-tag", tag)
            .body("{\"messages\":\"ZZ-PROMPT-MARKER\"}")
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 200);
        reply.bytes().await.unwrap();
    }
    assert_eq!(upstream.seen()[0].values("x-api-key"), ["sk-marker"]);

    let values = dump(&gateway).await;

    // The scan finds what is there, so its silence below means something.
    for present in ["tag-proof", "claude-x", "anthropic-messages"] {
        assert!(contains(&values, present), "{present}");
    }
    for absent in [
        "ZZ-PROMPT-MARKER",
        "ZZ-REPLY-MARKER",
        "torii_",
        &key[6..],
        "sk-marker",
    ] {
        assert!(!contains(&values, absent), "{absent}");
    }
}

#[tokio::test]
async fn a_long_model_name_is_cut_between_characters() {
    let (upstream, gateway, key) = setup().await;
    let name = "é".repeat(200);
    let answer = format!("{{\"model\":\"{name}\"}}").into_bytes();
    upstream.enqueue(Canned::new(200, &[], vec![answer]));

    post(&gateway, &key, "/p/prov/v1/messages").await;

    assert_eq!(only(&gateway).await.model, Some("é".repeat(128)));
}

#[tokio::test]
async fn a_nul_in_a_model_name_is_removed_and_the_usage_kept() {
    let (upstream, gateway, key) = setup().await;
    let answer = br#"{"model":"claude\u0000-x","usage":{"input_tokens":4,"output_tokens":6}}"#;
    upstream.enqueue(Canned::new(200, &[], vec![answer.to_vec()]));

    post(&gateway, &key, "/p/prov/v1/messages").await;

    let row = only(&gateway).await;
    assert_eq!(row.model.as_deref(), Some("claude-x"));
    assert_eq!(row.tokens, [Some(4), Some(6), None, None]);
}
