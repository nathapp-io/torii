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
        for hidden in ["zz-", "6543", "127.0.0.1", port.as_str()] {
            assert!(!text.contains(hidden), "{hidden}: {text}");
        }
    }
}
