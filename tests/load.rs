//! How many requests a key may have under way, and how much memory their
//! bodies take.

mod common;

use std::time::{Duration, UNIX_EPOCH};

use common::{Canned, FakeUpstream, TestGateway};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use torii::limits::parse_rule;
use torii::store::{GroupBy, ReportRow, Scope};

const MESSAGES: &str = "/p/prov/v1/messages";

async fn setup(load: &str) -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&config(&upstream, load)).await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

fn config(upstream: &FakeUpstream, load: &str) -> String {
    let address = upstream.addr;
    format!(
        "[load]\n{load}\n[providers.prov]\nbase_url = \"http://{address}\"\n\
         [providers.dead]\nbase_url = \"http://127.0.0.1:1\"\n"
    )
}

fn post(gateway: &TestGateway, key: &str, path: &str) -> reqwest::RequestBuilder {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    client.post(gateway.url(path)).header("x-api-key", key)
}

async fn status(gateway: &TestGateway, key: &str) -> u16 {
    let reply = post(gateway, key, MESSAGES).body("{}").send().await;
    let reply = reply.unwrap();
    let status = reply.status().as_u16();
    reply.bytes().await.unwrap();
    status
}

/// Waits until it is so; both counts change a moment after what a test sees.
async fn until(what: &str, so: impl Fn() -> bool) {
    let waited = tokio::time::timeout(Duration::from_secs(20), async {
        while !so() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    waited.await.unwrap_or_else(|_| panic!("never: {what}"));
}

fn under_way(gateway: &TestGateway) -> u32 {
    gateway.state.load.under_way(Scope::Key(1))
}

fn two_parts() -> Canned {
    Canned::new(200, &[], vec![b"one".to_vec(), b"two".to_vec()])
}

#[tokio::test]
async fn the_request_over_a_keys_cap_is_refused_and_leaves_no_row() {
    let (upstream, gateway, key) = setup("parallel_per_key = 1").await;
    let other = gateway.key("other").await;
    let resume = upstream.enqueue_paused(two_parts());
    let first = post(&gateway, &key, MESSAGES).body("{}").send().await;
    let first = first.unwrap();

    let second = post(&gateway, &key, MESSAGES).body("{}").send().await;
    let second = second.unwrap();

    assert_eq!(second.status().as_u16(), 429);
    assert_eq!(second.headers()["retry-after"], "1");
    let body: Value = serde_json::from_slice(&second.bytes().await.unwrap()).unwrap();
    assert_eq!(body["error"]["type"], "gateway_limit_exceeded");
    let message = "gateway key limit reached: 1 request at a time";
    assert_eq!(body["error"]["message"], message);
    assert_eq!(status(&gateway, &other).await, 200, "another key");
    resume.send(()).unwrap();
    assert_eq!(first.bytes().await.unwrap(), "onetwo");
    until("the slot is free", || under_way(&gateway) == 0).await;
    assert_eq!(status(&gateway, &key).await, 200);
    assert!(gateway.store.flush(Duration::from_secs(30)).await);
    let totals = gateway.store.use_by_key(std::time::UNIX_EPOCH).await;
    let requests: u64 = totals.unwrap().iter().map(|of| of.totals.requests).sum();
    assert_eq!(requests, 3, "the refused one is not counted");
}

#[tokio::test]
async fn a_projects_keys_share_its_cap() {
    let (upstream, gateway, key) = setup("parallel_per_project = 2").await;
    let other = gateway.key("other").await;
    let one = upstream.enqueue_paused(two_parts());
    let two = upstream.enqueue_paused(two_parts());
    let first = post(&gateway, &key, MESSAGES).body("{}").send().await;
    let second = post(&gateway, &other, MESSAGES).body("{}").send().await;

    let third = post(&gateway, &other, MESSAGES).body("{}").send().await;

    let body: Value = serde_json::from_slice(&third.unwrap().bytes().await.unwrap()).unwrap();
    let message = "project limit reached: 2 requests at a time";
    assert_eq!(body["error"]["message"], message);
    drop((one, two, first, second));
}

#[tokio::test]
async fn every_way_a_request_ends_frees_its_slot() {
    let (upstream, gateway, key) = setup("parallel_per_key = 1").await;

    // The caller leaves in the middle of the reply.
    upstream.enqueue_hanging(Canned::new(200, &[], vec![b"one".to_vec()]));
    let mut left = post(&gateway, &key, MESSAGES)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(left.chunk().await.unwrap().unwrap(), "one");
    assert_eq!(under_way(&gateway), 1);
    drop(left);
    until("free after a caller that left", || under_way(&gateway) == 0).await;

    // The provider breaks off.
    upstream.enqueue_truncated(Canned::new(200, &[], vec![b"one".to_vec()]));
    let broken = post(&gateway, &key, MESSAGES).body("{}").send().await;
    assert!(broken.unwrap().bytes().await.is_err());
    until("free after a cut reply", || under_way(&gateway) == 0).await;

    // No account, an unknown provider, and a limit that is reached.
    for path in ["/p/dead/v1/messages", "/p/absent/v1/messages"] {
        let reply = post(&gateway, &key, path).body("{}").send().await.unwrap();
        assert!(reply.status().as_u16() >= 400, "{path}");
        reply.bytes().await.unwrap();
        until(path, || under_way(&gateway) == 0).await;
    }
    let rule = parse_rule("day:requests=1").unwrap();
    gateway.store.set_key_limits(1, &[rule]).await.unwrap();
    assert_eq!(status(&gateway, &key).await, 429);
    until("free after a limit", || under_way(&gateway) == 0).await;
}

#[tokio::test]
async fn a_lower_cap_ends_nothing_that_is_under_way() {
    let (upstream, gateway, key) = setup("parallel_per_key = 3").await;
    let resume = [(); 3].map(|()| upstream.enqueue_paused(two_parts()));
    let mut replies = Vec::new();
    for _ in 0..3 {
        let reply = post(&gateway, &key, MESSAGES).body("{}").send().await;
        replies.push(reply.unwrap());
    }

    let lower = config(&upstream, "parallel_per_key = 1");
    std::fs::write(gateway.home.path().join("config.toml"), lower).unwrap();
    let changes = gateway.gateway.reload().await.unwrap();

    assert_eq!(changes.settings, ["load"]);
    assert_eq!(status(&gateway, &key).await, 429);
    for (resume, reply) in resume.into_iter().zip(replies) {
        resume.send(()).unwrap();
        assert_eq!(reply.bytes().await.unwrap(), "onetwo");
    }
    until("all are free", || under_way(&gateway) == 0).await;
    assert_eq!(status(&gateway, &key).await, 200);
}

fn chunked(parts: &[&'static str]) -> reqwest::Body {
    let parts: Vec<std::io::Result<&'static str>> = parts.iter().map(|part| Ok(*part)).collect();
    reqwest::Body::wrap_stream(futures_util::stream::iter(parts))
}

#[tokio::test]
async fn a_body_takes_memory_until_its_reply_begins() {
    let (upstream, gateway, key) = setup("").await;
    let load = gateway.state.load.clone();
    // With and without a declared length.
    for body in ["123456".into(), chunked(&["123", "456"])] {
        let release = upstream.enqueue_held(Canned::new(200, &[], vec![b"ok".to_vec()]));
        let sent = tokio::spawn(post(&gateway, &key, MESSAGES).body(body).send());
        until("the body is kept", || load.body_bytes() == 6).await;

        release.send(()).unwrap();
        assert_eq!(sent.await.unwrap().unwrap().status().as_u16(), 200);
        until("it is given back", || load.body_bytes() == 0).await;
    }
}

#[tokio::test]
async fn over_the_budget_a_body_arrives_whole_and_is_tried_once() {
    let (upstream, gateway, key) = setup("body_memory_mb = 32").await;
    let limit = 32 << 20;
    let mut others = gateway.state.load.kept(limit);
    assert!(others.grow(limit - 4));

    for body in ["123456".into(), chunked(&["123", "456"])] {
        // A second account would be asked, were the body still there.
        upstream.enqueue(Canned::new(429, &[], vec![]));
        let before = upstream.seen().len();

        let reply = post(&gateway, &key, MESSAGES).body(body).send().await;

        assert_eq!(reply.unwrap().status().as_u16(), 429);
        let seen = upstream.seen();
        assert_eq!(seen.len(), before + 1, "it was sent again");
        assert_eq!(seen[before].body, b"123456");
        let left = || gateway.state.load.body_bytes() == limit - 4;
        until("only the others' memory is taken", left).await;
        // Both accounts are to be there for the next one.
        for id in [1, 2] {
            gateway.pool.clear(id);
        }
    }
    drop(others);
    assert_eq!(gateway.state.load.body_bytes(), 0);
}

#[tokio::test]
async fn a_caller_that_leaves_while_it_sends_gives_both_back() {
    let (upstream, gateway, key) = setup("parallel_per_key = 1").await;
    let address = gateway.base.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let head = format!(
        "POST {MESSAGES} HTTP/1.1\r\nhost: {address}\r\nx-api-key: {key}\r\n\
         content-length: 1000\r\n\r\n0123456789"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let load = gateway.state.load.clone();
    until("it has begun", || load.body_bytes() == 10).await;
    assert_eq!(under_way(&gateway), 1);

    drop(stream);

    until("the memory is back", || load.body_bytes() == 0).await;
    until("the slot is back", || under_way(&gateway) == 0).await;
    assert!(upstream.seen().is_empty());
}

/// Else it would see a broken connection, and no `retry-after`.
#[tokio::test]
async fn a_refusal_reaches_a_caller_that_is_still_sending() {
    let (upstream, gateway, key) = setup("parallel_per_key = 1").await;
    let _paused = upstream.enqueue_paused(two_parts());
    let _first = post(&gateway, &key, MESSAGES)
        .body("{}")
        .send()
        .await
        .unwrap();
    let address = gateway.base.strip_prefix("http://").unwrap();
    // More than the buffers of a connection hold.
    let body = vec![b'x'; 20 << 20];
    for (path, line) in [
        (MESSAGES, "HTTP/1.1 429"),
        ("/p/absent/v1/messages", "HTTP/1.1 404"),
    ] {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nhost: {address}\r\nx-api-key: {key}\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();

        let sent = stream.write_all(&body).await;

        assert!(sent.is_ok(), "{path}: {sent:?}");
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with(line), "{path}: {reply}");
    }
    assert_eq!(gateway.state.load.body_bytes(), 0, "nothing of it is kept");
}

#[tokio::test]
async fn a_reply_that_finds_no_memory_arrives_whole_and_its_use_is_unknown() {
    let (upstream, gateway, key) = setup("body_memory_mb = 32").await;
    let usage = r#"{"model":"m","usage":{"input_tokens":3,"output_tokens":4}}"#;
    // More than a reply may take without room for it.
    let body = format!("{}{usage}", " ".repeat(1 << 17));
    let event = format!("data: {body}\n\n");
    for (media, text) in [("application/json", body), ("text/event-stream", event)] {
        let headers = [("content-type", media)];
        let limit = 16 << 20;

        for (taken, tokens) in [(0, 7), (limit, 0)] {
            let mut others = gateway.state.load.for_reply(-1, limit, limit);
            assert!(others.grow(taken));
            let chunks = vec![text.as_bytes().to_vec()];
            upstream.enqueue(Canned::new(200, &headers, chunks));
            let before = gateway
                .store
                .report(GroupBy::Key, UNIX_EPOCH)
                .await
                .unwrap();

            let reply = post(&gateway, &key, MESSAGES).body("{}").send().await;

            assert_eq!(reply.unwrap().text().await.unwrap(), text);
            let after = gateway
                .store
                .report(GroupBy::Key, UNIX_EPOCH)
                .await
                .unwrap();
            let sum = |rows: &[ReportRow]| rows.iter().map(|row| row.totals.tokens).sum::<u64>();
            assert_eq!(sum(&after) - sum(&before), tokens);
        }
    }
    assert_eq!(gateway.state.load.reply_bytes(), 0);
}

/// Else it could hold large replies to have the use of further ones not counted.
#[tokio::test]
async fn a_key_whose_replies_found_no_memory_is_refused_if_its_use_is_limited() {
    let (_upstream, gateway, key) = setup("").await;
    let of_key = Scope::Key(1);
    let of_project = Scope::Project(1);
    let mut held = gateway.state.load.for_reply(1, 100, 100);
    assert!(held.grow(100));
    assert!(!gateway.state.load.for_reply(1, 100, 100).grow(1));

    // What it says, for a limit of the key and then one of its project.
    for (scope, rule, refused) in [
        (of_key, "day:requests=100", false),
        (of_key, "day:tokens=1000000", true),
        (of_key, "month:cost=1000", true),
        (of_project, "day:tokens=1000000", true),
    ] {
        let rules = [parse_rule(rule).unwrap()];
        let (of_key, of_project) = match scope {
            Scope::Key(_) => (&rules[..], &[][..]),
            Scope::Project(_) => (&[][..], &rules[..]),
        };
        let store = &gateway.store;
        store.set_key_limits(1, of_key).await.unwrap();
        store
            .set_project_limits("default", of_project)
            .await
            .unwrap();

        let reply = post(&gateway, &key, MESSAGES).body("{}").send().await;

        let reply = reply.unwrap();
        assert_eq!(reply.status().as_u16() == 429, refused, "{rule}");
        if refused {
            assert_eq!(reply.headers()["retry-after"], "1");
            let body: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
            let message = "gateway key limit reached: no memory is left to count the use of \
                           its large replies";
            assert_eq!(body["error"]["message"], message);
        }
    }

    drop(held);
    assert_eq!(status(&gateway, &key).await, 200);
}
