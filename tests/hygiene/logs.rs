//! What reaches the log.

use std::collections::BTreeSet;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use tower::ServiceExt;
use tracing::Level;
use tracing::subscriber::NoSubscriber;

use super::common::{CLOSED_PORT, Canned, FakeUpstream, TestGateway};

const FIELDS: [&str; 8] = [
    "account_id",
    "attempts",
    "key_id",
    "latency_ms",
    "provider",
    "request_id",
    "status",
    "wire",
];

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// The `name=value` pairs of each request line.
fn request_lines(log: &str) -> Vec<Vec<(String, String)>> {
    log.lines()
        .filter_map(|line| line.split_once(": request "))
        .map(|(_, fields)| {
            fields
                .split_whitespace()
                .map(|pair| {
                    let (name, value) = pair.split_once('=').unwrap();
                    (name.to_string(), value.to_string())
                })
                .collect()
        })
        .collect()
}

fn value<'a>(line: &'a [(String, String)], name: &str) -> Option<&'a str> {
    line.iter()
        .find(|(found, _)| found == name)
        .map(|(_, value)| value.as_str())
}

fn reply(status: u16) -> Canned {
    let body = r#"{"model":"ZZ-REPLY-MARKER","content":"ZZ-REPLY-MARKER"}"#;
    Canned::new(status, &[], vec![body.into()])
}

async fn post(gateway: &TestGateway, target: &str, key: &str) -> u16 {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client
        .post(gateway.url(target))
        .header("x-api-key", key)
        .header("x-torii-tag", "ZZ-TAG-MARKER")
        .header("x-extra", "ZZ-HEADER-MARKER")
        .body(r#"{"model":"ZZ-MODEL-MARKER","prompt":"ZZ-PROMPT-MARKER"}"#)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    response.bytes().await.unwrap();
    status
}

/// Captures what this thread logs until the guards are dropped.
fn capture() -> (Captured, impl Sized) {
    // Only this thread is captured; the test runtime runs everything on it.
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // test's thread could be cached as disabled; a second one prevents that.
    let second = tracing::Dispatch::new(NoSubscriber::default());
    let guard = tracing::subscriber::set_default(subscriber);
    (captured, (guard, second))
}

#[tokio::test]
async fn a_caller_that_leaves_during_the_slowdown_is_logged_as_refused() {
    let (captured, _guards) = capture();
    let gateway = TestGateway::start_on_sqlite("").await;
    tokio::time::pause();
    let send = || {
        let peer: SocketAddr = "192.0.2.9:1".parse().unwrap();
        let request = Request::post("/p/absent/v1/messages")
            .header("x-api-key", "torii_wrong")
            .extension(ConnectInfo(peer))
            .body(Body::empty())
            .unwrap();
        gateway.app.clone().oneshot(request)
    };
    for _ in 0..5 {
        send().await.unwrap();
    }

    let left = tokio::time::timeout(Duration::from_millis(500), send()).await;

    assert!(left.is_err(), "the sixth refusal did not wait");
    let lines = request_lines(&captured.text());
    assert_eq!(lines.len(), 6);
    assert_eq!(value(&lines[5], "status"), Some("401"));
}

#[tokio::test]
async fn logs_contain_no_secret_no_key_no_body() {
    let (captured, _guards) = capture();

    let upstream = FakeUpstream::start().await;
    let address = upstream.addr;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{address}\"\n\
         [providers.lone]\nbase_url = \"http://{address}\"\n\
         [providers.dead]\nbase_url = \"http://{CLOSED_PORT}\"\n"
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-marker-one").await;
    gateway.account("prov", "two", "sk-marker-two").await;
    gateway.account("lone", "one", "sk-marker-lone").await;
    gateway.account("dead", "one", "sk-marker-dead").await;
    let key = gateway.key("caller").await;
    let limited = gateway.key("limited").await;
    let rule = torii::limits::parse_rule("day:requests=1").unwrap();
    gateway.store.set_key_limits(2, &[rule]).await.unwrap();
    let query = "?q=ZZ-QUERY-MARKER";
    let to = |provider: &str| format!("/p/{provider}/v1/messages{query}");

    upstream.enqueue(reply(200));
    assert_eq!(post(&gateway, &to("prov"), &key).await, 200);
    upstream.enqueue(reply(429));
    upstream.enqueue(reply(200));
    assert_eq!(post(&gateway, &to("prov"), &key).await, 200);
    upstream.enqueue(reply(401));
    assert_eq!(post(&gateway, &to("lone"), &key).await, 401);
    let wrong = "torii_ZZ-BADKEY-MARKER";
    assert_eq!(post(&gateway, &to("prov"), wrong).await, 401);
    upstream.enqueue(reply(200));
    assert_eq!(post(&gateway, &to("prov"), &limited).await, 200);
    assert_eq!(post(&gateway, &to("prov"), &limited).await, 429);
    assert_eq!(post(&gateway, &to("dead"), &key).await, 502);
    assert_eq!(post(&gateway, &to("zz-path-marker"), &key).await, 404);

    let log = captured.text();
    // The capture works, so the absences below mean something.
    assert!(log.contains("provider=\"prov\""), "{log}");
    assert!(log.contains("account failed"), "{log}");
    assert!(log.contains("no reply"), "{log}");
    let secrets = [
        key.as_str(),
        limited.as_str(),
        "sk-marker",
        "torii_",
        "-MARKER",
        "-marker",
    ];
    for secret in secrets {
        assert!(!log.contains(secret), "{secret} in:\n{log}");
    }
    assert!(!log.contains(" account="), "{log}");

    let lines = request_lines(&log);
    let found: Vec<_> = lines
        .iter()
        .map(|line| {
            let pick = |name| value(line, name).unwrap_or("-");
            (
                pick("key_id"),
                pick("account_id"),
                pick("status"),
                pick("attempts"),
            )
        })
        .collect();
    let expected = [
        ("1", "1", "200", "1"),
        ("1", "2", "200", "2"),
        ("1", "3", "401", "1"),
        ("-", "-", "401", "0"),
        ("2", "2", "200", "1"),
        ("2", "-", "429", "0"),
        ("1", "-", "502", "3"),
        ("1", "-", "404", "0"),
    ];
    assert_eq!(found, expected, "{log}");
    for line in &lines {
        let names: BTreeSet<&str> = line.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.iter().all(|name| FIELDS.contains(name)), "{names:?}");
        for name in ["request_id", "wire", "status", "latency_ms", "attempts"] {
            assert!(names.contains(name), "{name}: {names:?}");
        }
    }
    let first: BTreeSet<&str> = lines[0].iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(first, BTreeSet::from(FIELDS));
    assert_eq!(value(&lines[0], "wire"), Some("\"anthropic-messages\""));
}

/// Of a request that torii refuses, the log is the only record.
#[tokio::test]
async fn the_log_has_the_id_that_the_caller_was_told() {
    let (captured, _guards) = capture();
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(reply(200));
    let address = upstream.addr;
    let toml = format!("[providers.prov]\nbase_url = \"http://{address}\"\n");
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let mut told = Vec::new();
    for (path, key, status) in [
        ("/p/prov/v1/messages", key.as_str(), 200),
        ("/p/prov/v1/messages", "torii_wrong", 401),
        ("/p/absent/v1/messages", key.as_str(), 404),
    ] {
        let request = client.post(gateway.url(path)).header("x-api-key", key);
        let got = request.body("{}").send().await.unwrap();
        assert_eq!(got.status(), status, "{path}");
        let id = got.headers()["x-torii-request-id"].to_str().unwrap();
        told.push(format!("\"{id}\""));
        got.bytes().await.unwrap();
    }

    let log = captured.text();
    let lines = request_lines(&log);
    let logged: Vec<_> = lines.iter().map(|line| value(line, "request_id")).collect();
    let told: Vec<_> = told.iter().map(|id| Some(id.as_str())).collect();
    assert_eq!(logged, told, "{log}");
}

#[tokio::test]
async fn a_failed_upstream_call_logs_its_cause_without_the_url_or_secret() {
    let (captured, _guards) = capture();
    let toml = format!("[providers.dead]\nbase_url = \"http://{CLOSED_PORT}\"\n");
    let gateway = TestGateway::start(&toml).await;
    gateway.account("dead", "one", "sk-marker-dead").await;
    let key = gateway.key("caller").await;

    assert_eq!(post(&gateway, "/p/dead/v1/messages", &key).await, 502);

    let log = captured.text();
    let line = log.lines().find(|line| line.contains("no reply")).unwrap();
    let (_, cause) = line.split_once("cause=").expect("no cause field");
    assert!(
        cause.to_lowercase().contains("connection refused"),
        "{line}"
    );
    for absent in ["127.0.0.1", "sk-marker", "torii_", "http://"] {
        assert!(!line.contains(absent), "{absent} in {line}");
    }
}
