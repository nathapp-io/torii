//! What is logged or kept, how bad keys are slowed, the decision route and the
//! default address.

mod common;
#[path = "hygiene/logs.rs"]
mod logs;
#[path = "hygiene/replaced.rs"]
mod replaced;

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use common::{Canned, FakeUpstream, TestGateway};
use tokio::time::Instant;
use torii::config::Config;
use tower::ServiceExt;

/// The status of one request from `peer`, sent straight to the router so that
/// no network wait moves the paused clock, and how long it took.
async fn timed(gateway: &TestGateway, peer: &str, key: &str) -> (StatusCode, Duration) {
    let peer: SocketAddr = peer.parse().unwrap();
    // The provider is not configured, so a good key is answered without any
    // upstream call.
    let request = Request::post("/p/absent/v1/messages")
        .header("x-api-key", key)
        .extension(ConnectInfo(peer))
        .body(Body::empty())
        .unwrap();
    let started = Instant::now();
    let response = gateway.app.clone().oneshot(request).await.unwrap();
    (response.status(), started.elapsed())
}

#[tokio::test]
async fn repeated_bad_keys_are_slowed() {
    let gateway = TestGateway::start_on_sqlite("").await;
    let key = gateway.key("caller").await;
    tokio::time::pause();
    let second = Duration::from_secs(1);

    // The port differs each time: only the address counts.
    for port in 1..=5 {
        let peer = format!("192.0.2.1:{port}");
        let (status, took) = timed(&gateway, &peer, "torii_wrong").await;
        assert_eq!(status, 401);
        assert!(took < second, "{port}: {took:?}");
    }
    let (status, took) = timed(&gateway, "192.0.2.1:6", "torii_wrong").await;
    assert_eq!(status, 401);
    assert!(took >= second, "{took:?}");

    let (status, took) = timed(&gateway, "192.0.2.1:7", &key).await;
    assert_eq!(status, 404);
    assert!(took < second, "a valid key was delayed: {took:?}");
    let (_, took) = timed(&gateway, "192.0.2.2:1", "torii_wrong").await;
    assert!(took < second, "another address was delayed: {took:?}");

    tokio::time::advance(Duration::from_secs(60)).await;
    let (_, took) = timed(&gateway, "192.0.2.1:8", "torii_wrong").await;
    assert!(
        took < second,
        "still slowed after 60 quiet seconds: {took:?}"
    );
}

#[tokio::test]
async fn only_so_many_refusals_wait_for_one_address() {
    let gateway = TestGateway::start_on_sqlite("").await;
    tokio::time::pause();
    let second = Duration::from_secs(1);
    for _ in 0..5 {
        timed(&gateway, "192.0.2.1:1", "torii_wrong").await;
    }

    let many = (0..20).map(|_| timed(&gateway, "192.0.2.1:1", "torii_wrong"));
    let answers = futures_util::future::join_all(many).await;

    assert!(answers.iter().all(|(status, _)| *status == 401));
    let waited = answers.iter().filter(|(_, took)| *took >= second).count();
    assert_eq!(waited, 8);
    // Their places are free again.
    let (_, took) = timed(&gateway, "192.0.2.1:1", "torii_wrong").await;
    assert!(took >= second, "{took:?}");
}

async fn timed_forwarded(
    gateway: &TestGateway,
    peer: &str,
    key: &str,
    forwarded: &str,
) -> (StatusCode, Duration) {
    let peer: SocketAddr = peer.parse().unwrap();
    let request = Request::post("/p/absent/v1/messages")
        .header("x-api-key", key)
        .header("x-forwarded-for", forwarded)
        .extension(ConnectInfo(peer))
        .body(Body::empty())
        .unwrap();
    let started = Instant::now();
    let response = gateway.app.clone().oneshot(request).await.unwrap();
    (response.status(), started.elapsed())
}

#[tokio::test]
async fn trusted_forwarded_callers_have_independent_slowdown_buckets() {
    let gateway = TestGateway::start_on_sqlite("trusted_proxies = [\"198.51.100.0/24\"]").await;
    tokio::time::pause();
    for _ in 0..5 {
        let (status, took) =
            timed_forwarded(&gateway, "198.51.100.2:80", "torii_wrong", "192.0.2.1").await;
        assert_eq!(status, 401);
        assert!(took < Duration::from_secs(1));
    }
    let (status, took) =
        timed_forwarded(&gateway, "198.51.100.2:80", "torii_wrong", "192.0.2.2").await;
    assert_eq!(status, 401);
    assert!(took < Duration::from_secs(1));
}

#[tokio::test]
async fn repeated_same_forwarded_caller_is_slowed() {
    let gateway = TestGateway::start_on_sqlite("trusted_proxies = [\"198.51.100.0/24\"]").await;
    tokio::time::pause();
    for _ in 0..5 {
        timed_forwarded(&gateway, "198.51.100.2:80", "torii_wrong", "192.0.2.1").await;
    }
    let (status, took) =
        timed_forwarded(&gateway, "198.51.100.2:80", "torii_wrong", "192.0.2.1").await;
    assert_eq!(status, 401);
    assert!(took >= Duration::from_secs(1), "{took:?}");
}

#[tokio::test]
async fn untrusted_forwarded_addresses_do_not_split_slowdown_bucket() {
    let gateway = TestGateway::start_on_sqlite("").await;
    tokio::time::pause();
    for value in [
        "192.0.2.1",
        "192.0.2.2",
        "192.0.2.3",
        "192.0.2.4",
        "192.0.2.5",
    ] {
        timed_forwarded(&gateway, "198.51.100.2:80", "torii_wrong", value).await;
    }
    let (status, took) =
        timed_forwarded(&gateway, "198.51.100.2:80", "torii_wrong", "192.0.2.6").await;
    assert_eq!(status, 401);
    assert!(took >= Duration::from_secs(1), "{took:?}");
}

#[tokio::test]
async fn decision_route_round_trip() {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.decision]\nbase_url = \"http://{}\"\nwire = \"opaque\"\nauth = \"bearer\"",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway
        .account("decision", "one", "sk-marker-decision")
        .await;
    let key = gateway.key("nax").await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let route = "/t/nax-command-safety/v1/systemone";
    let sent = r#"{"command":  "ls"}"#;
    let replies = [
        (200_u16, r#"{"verdict":"allow"}"#),
        (401, r#"{"error":"bad token"}"#),
        (413, r#"{"error":"too large"}"#),
    ];

    for (status, body) in replies {
        let headers = [("content-type", "application/json")];
        upstream.enqueue(Canned::new(status, &headers, vec![body.into()]));

        let reply = client
            .post(gateway.url(&format!("/p/decision{route}")))
            .bearer_auth(&key)
            .body(sent)
            .send()
            .await
            .unwrap();

        assert_eq!(reply.status(), status);
        assert_eq!(reply.text().await.unwrap(), body);
    }
    let seen = upstream.seen();
    assert_eq!(seen.len(), 3);
    for request in seen {
        assert_eq!(request.path_and_query, route);
        assert_eq!(
            request.values("authorization"),
            ["Bearer sk-marker-decision"]
        );
        assert_eq!(request.body, sent.as_bytes());
    }
}

#[tokio::test]
async fn proxy_identity_headers_are_removed_and_request_id_is_forwarded() {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.decision]\nbase_url = \"http://{}\"\nwire = \"opaque\"\nauth = \"bearer\"",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway
        .account("decision", "one", "sk-marker-decision")
        .await;
    let key = gateway.key("nax").await;
    upstream.enqueue(Canned::new(200, &[], vec![b"{}".to_vec()]));
    let names = [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-port",
        "x-forwarded-proto",
        "x-real-ip",
        "x-client-ip",
        "x-cluster-client-ip",
        "true-client-ip",
        "cf-connecting-ip",
    ];
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client
        .post(gateway.url("/p/decision/v1/messages"))
        .bearer_auth(key);
    for name in names {
        request = request.header(name, "192.0.2.1");
    }
    let reply = request
        .header("x-request-id", "request-1")
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    let seen = upstream.seen();
    assert_eq!(seen.len(), 1);
    for name in names {
        assert!(seen[0].values(name).is_empty(), "{name}");
    }
    assert_eq!(seen[0].values("x-request-id"), ["request-1"]);
}

/// The LAN address is not tried, because a machine need not have one: what is
/// bound shows that nothing there could be answered.
#[tokio::test]
async fn binds_loopback_by_default() {
    let config = Config::parse("").unwrap();
    assert_eq!(config.listen.to_string(), "127.0.0.1:8060");
    // The web UI is off unless asked for, and then on loopback too.
    assert!(!config.ui.enabled);
    assert_eq!(config.ui.listen.to_string(), "127.0.0.1:8061");

    // What `serve` calls, on any free port, so that a gateway already on 8060
    // does not fail the test.
    let listener = torii::data_listener(&config, Some(0)).await.unwrap();

    let bound = listener.local_addr().unwrap();
    assert_eq!(bound.ip().to_string(), "127.0.0.1");
    assert_ne!(bound.port(), 8060);
}

/// An address that leads nowhere: the error and the log say why and nothing of
/// where.
#[test]
fn a_database_that_cannot_be_reached_is_not_named() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let port = closed.port().to_string();
    let cases = [
        (
            "postgres://zz-user:zz-password@zz-host.invalid:6543/zz-database".to_string(),
            "name lookup failed",
        ),
        (
            format!("postgres://zz-user:zz-password@{closed}/zz-database"),
            "connection refused",
        ),
        (
            "postgres://zz-user:zz-password@zz-host.invalid/zz-database?zz-setting=zz-value"
                .to_string(),
            "a setting torii does not know",
        ),
    ];

    for (url, cause) in cases {
        let home = tempfile::TempDir::new().unwrap();
        let config = home.path().join("config.toml");
        std::fs::write(config, "listen = \"127.0.0.1:0\"").unwrap();
        let output = assert_cmd::Command::from_std(common::torii_serve(home.path()))
            .env("TORII_DATABASE_URL", &url)
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();

        let text = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{text}");
        assert!(text.contains(cause), "{cause}: {text}");
        // The time of a line may hold the digits of a port.
        let said: Vec<&str> = text
            .lines()
            .map(|line| line.split_once("Z ").map_or(line, |(_, said)| said))
            .collect();
        for hidden in ["zz-", "6543", "127.0.0.1", port.as_str()] {
            let shown = said.iter().any(|said| said.contains(hidden));
            assert!(!shown, "{hidden}: {text}");
        }
    }
}
