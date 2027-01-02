//! What happens to the request body: replayed, streamed once, or broken off.

use std::time::Duration;

use rand::RngExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::TestGateway;
use crate::{account, client, reply, secrets, setup, setup_with, status, toml};

const LIMIT: usize = 33_554_432;

fn random(len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    rand::rng().fill(bytes.as_mut_slice());
    bytes
}

fn chunked(bytes: &[u8]) -> reqwest::Body {
    let parts: Vec<std::io::Result<Vec<u8>>> = bytes
        .chunks(1 << 20)
        .map(|part| Ok(part.to_vec()))
        .collect();
    reqwest::Body::wrap_stream(futures_util::stream::iter(parts))
}

async fn upload(gateway: &TestGateway, key: &str, body: impl Into<reqwest::Body>) -> u16 {
    client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", key)
        .body(body)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Sends the head of a request declaring `length` bytes of body.
async fn start_upload(gateway: &TestGateway, key: &str, length: usize) -> TcpStream {
    let address = gateway.base.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let head = format!(
        "POST /p/prov/v1/messages HTTP/1.1\r\nhost: {address}\r\nx-api-key: {key}\r\n\
         content-length: {length}\r\nconnection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream
}

async fn status_line(stream: &mut TcpStream) -> String {
    let mut start = [0; 12];
    stream.read_exact(&mut start).await.unwrap();
    String::from_utf8_lossy(&start).into_owned()
}

#[tokio::test]
async fn a_body_at_the_limit_is_replayed_to_the_next_account() {
    let (upstream, gateway, key) = setup().await;
    let sent = random(LIMIT);
    upstream.enqueue(reply(429));

    assert_eq!(upload(&gateway, &key, sent.clone()).await, 200);

    let seen = upstream.seen();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].body == sent && seen[1].body == sent);
}

#[tokio::test]
async fn a_chunked_body_is_replayed_with_the_same_framing() {
    let (upstream, gateway, key) = setup().await;
    let sent = random(3 << 20);
    upstream.enqueue(reply(429));

    assert_eq!(upload(&gateway, &key, chunked(&sent)).await, 200);

    let seen = upstream.seen();
    assert_eq!(seen.len(), 2);
    for one in seen {
        assert!(one.body == sent);
        assert_eq!(one.values("transfer-encoding"), ["chunked"]);
        assert!(one.values("content-length").is_empty());
    }
}

#[tokio::test]
async fn oversize_body_is_forwarded_once_without_retry() {
    for declared in [true, false] {
        let (upstream, gateway, key) = setup().await;
        let sent = random(LIMIT + 1);
        upstream.enqueue(reply(429));
        let body = if declared {
            reqwest::Body::from(sent.clone())
        } else {
            chunked(&sent)
        };

        assert_eq!(upload(&gateway, &key, body).await, 429, "{declared}");

        let seen = upstream.seen();
        assert_eq!(seen.len(), 1, "{declared}");
        assert!(seen[0].body == sent, "{declared}");
        let length = seen[0].values("content-length");
        assert_eq!(length.len(), usize::from(declared), "{declared}");
        // The reply still counted against the account.
        assert_eq!(status(&gateway, &key).await, 200);
        assert_eq!(secrets(&upstream)[1], "sk-two", "{declared}");
    }
}

/// Sends `size` bytes of a chunked body and then a chunk header that is not one.
async fn broken_upload(gateway: &TestGateway, key: &str, size: usize) -> String {
    let address = gateway.base.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let head = format!(
        "POST /p/prov/v1/messages HTTP/1.1\r\nhost: {address}\r\nx-api-key: {key}\r\n\
         transfer-encoding: chunked\r\nconnection: close\r\n\r\n{size:x}\r\n"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&vec![b'a'; size]).await.unwrap();
    stream.write_all(b"\r\nnot-a-size\r\n").await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    reply
}

#[tokio::test]
async fn a_timeout_during_a_streamed_upload_does_not_cool_the_account() {
    let (upstream, gateway, key) = setup_with("idle_timeout_secs = 1").await;
    let mut stream = start_upload(&gateway, &key, LIMIT + 2).await;
    // One byte is never sent, so the upload cannot finish.
    stream.write_all(&vec![b'a'; LIMIT + 1]).await.unwrap();

    assert_eq!(status_line(&mut stream).await, "HTTP/1.1 502");
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-one"]);
}

#[tokio::test]
async fn slow_oversize_upload_that_finishes_does_not_cool_the_account() {
    let (upstream, gateway, key) = setup_with("idle_timeout_secs = 10").await;
    upstream.enqueue_stalled(reply(200), Duration::from_secs(30));
    let mut stream = start_upload(&gateway, &key, LIMIT + 1).await;
    stream.write_all(&vec![b'a'; LIMIT]).await.unwrap();
    // The upload finishes late, and the provider then says nothing.
    tokio::time::sleep(Duration::from_secs(1)).await;
    stream.write_all(b"a").await.unwrap();

    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    assert!(answer.contains("may have done the work"), "{answer}");
    assert_eq!(upstream.seen()[0].body.len(), LIMIT + 1);
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-one"]);
}

#[tokio::test]
async fn a_send_error_on_an_oversize_body_does_not_cool_the_account() {
    let gateway = TestGateway::start(&toml("127.0.0.1:1", "")).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    let mut stream = start_upload(&gateway, &key, LIMIT + 1).await;

    assert_eq!(status_line(&mut stream).await, "HTTP/1.1 502");
    let id = account(&gateway, "one").await.id;
    assert_eq!(gateway.pool.cooling_until(id), None);
}

#[tokio::test]
async fn a_stalled_upload_is_400_and_does_not_cool_the_account() {
    let (upstream, gateway, key) = setup_with("idle_timeout_secs = 1").await;
    let mut stream = start_upload(&gateway, &key, 10).await;
    stream.write_all(b"abc").await.unwrap();

    let mut answer = String::new();
    let read = stream.read_to_string(&mut answer);
    tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .expect("the gateway kept waiting for the body")
        .unwrap();

    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    assert!(answer.contains("gateway_bad_request"), "{answer}");
    assert!(
        answer.contains("the request body could not be read"),
        "{answer}"
    );
    assert!(upstream.seen().is_empty());
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-one"]);
}

#[tokio::test]
async fn caller_body_error_does_not_cool_any_account() {
    // Within the limit, and past it where the body is already being forwarded.
    for size in [10, LIMIT + 1] {
        let (upstream, gateway, key) = setup().await;

        let answer = broken_upload(&gateway, &key, size).await;

        assert!(answer.starts_with("HTTP/1.1 400"), "{size}: {answer}");
        assert!(answer.contains("gateway_bad_request"), "{size}: {answer}");
        assert!(upstream.seen().is_empty(), "{size}");
        assert_eq!(status(&gateway, &key).await, 200);
        assert_eq!(secrets(&upstream), ["sk-one"], "{size}");
    }
}
