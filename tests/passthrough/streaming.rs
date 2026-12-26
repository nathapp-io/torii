//! Replies are relayed as they arrive, and cut when the provider goes quiet.

use std::time::{Duration, Instant};

use crate::common::Canned;
use crate::{client, setup};

const SSE: &[(&str, &str)] = &[("content-type", "text/event-stream")];

#[tokio::test]
async fn streams_incrementally() {
    let (upstream, gateway, key) = setup("").await;
    let chunks = vec![b"data: 1\n\n".to_vec(), b"data: 2\n\n".to_vec()];
    upstream.enqueue(Canned::new(200, SSE, chunks).delayed(Duration::from_secs(4)));

    let started = Instant::now();
    let mut reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap();
    let first = reply.chunk().await.unwrap().unwrap();

    assert_eq!(first, "data: 1\n\n");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(reply.bytes().await.unwrap(), "data: 2\n\n");
}

#[tokio::test]
async fn sse_events_split_across_chunks_arrive_unchanged() {
    let (upstream, gateway, key) = setup("").await;
    let chunks: Vec<Vec<u8>> = [
        "event: message_st",
        "art\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"m\"",
        "}}\r\n\r",
        "\n: keep-alive\n\ndata: [DO",
        "NE]\n\n",
    ]
    .into_iter()
    .map(|part| part.as_bytes().to_vec())
    .collect();
    upstream.enqueue(Canned::new(200, SSE, chunks.clone()).delayed(Duration::from_millis(20)));

    let reply = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.headers()["content-type"], "text/event-stream");
    assert_eq!(reply.bytes().await.unwrap(), chunks.concat());
}

#[tokio::test]
async fn idle_upstream_is_cut_after_the_idle_timeout() {
    let (upstream, gateway, key) = setup("idle_timeout_secs = 1").await;
    let chunks = vec![b"data: 1\n\n".to_vec(), b"data: 2\n\n".to_vec()];
    upstream.enqueue(Canned::new(200, SSE, chunks).delayed(Duration::from_secs(30)));

    let started = Instant::now();
    let mut reply = client()
        .get(gateway.url("/p/prov/models"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.chunk().await.unwrap().unwrap(), "data: 1\n\n");
    let end = reply.chunk().await;

    assert!(end.is_err(), "a cut reply must not look complete");
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[tokio::test]
async fn a_slow_reply_that_keeps_moving_is_not_cut() {
    let (upstream, gateway, key) = setup("idle_timeout_secs = 2").await;
    let chunks = vec![b"x".to_vec(); 6];
    upstream.enqueue(Canned::new(200, SSE, chunks).delayed(Duration::from_millis(500)));

    let started = Instant::now();
    let reply = client()
        .get(gateway.url("/p/prov/models"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.bytes().await.unwrap(), "xxxxxx");
    assert!(started.elapsed() > Duration::from_secs(2));
}

#[tokio::test]
async fn silence_before_the_response_headers_is_502() {
    let (upstream, gateway, key) = setup("idle_timeout_secs = 1").await;
    upstream.enqueue_stalled(Canned::new(200, &[], vec![]), Duration::from_secs(30));

    let started = Instant::now();
    let reply = client()
        .get(gateway.url("/p/prov/models"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status(), 502);
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[tokio::test]
async fn dropped_upstream_reply_is_not_presented_as_complete() {
    let (upstream, gateway, key) = setup("").await;
    let chunks = vec![b"partial".to_vec()];
    upstream.enqueue_truncated(Canned::new(200, SSE, chunks).delayed(Duration::from_millis(200)));

    let mut reply = client()
        .get(gateway.url("/p/prov/models"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.chunk().await.unwrap().unwrap(), "partial");
    assert!(reply.chunk().await.is_err());
}
