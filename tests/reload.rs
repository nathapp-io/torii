//! A config taken while the gateway serves.

mod common;
#[path = "reload/in_flight.rs"]
mod in_flight;
#[path = "reload/secrets.rs"]
mod secrets;

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{
    ANY_PORT, Canned, FakeUpstream, TestDb, TestGateway, give_key, serve_listening, setup,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use torii::live::Changes;
use tracing::subscriber::NoSubscriber;

const MESSAGE_START: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-x\",\"usage\":",
    "{\"input_tokens\":4,\"output_tokens\":1}}}\n\n",
);
const MESSAGE_DELTA: &str = concat!(
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":6}}\n\n",
);

/// One provider's table. A token of `claude-x` costs `usd`.
fn provider(id: &str, upstream: &FakeUpstream, usd: u32) -> String {
    let per_million = f64::from(usd) * 1e6;
    format!(
        "[providers.{id}]\nbase_url = \"http://{}\"\n\
         [providers.{id}.prices]\n\
         claude-x = {{ input = {per_million:?}, output = {per_million:?} }}\n",
        upstream.addr
    )
}

fn streamed() -> Canned {
    let events = [MESSAGE_START, MESSAGE_DELTA];
    let chunks = events.iter().map(|event| event.as_bytes().to_vec());
    let headers = [("content-type", "text/event-stream")];
    Canned::new(200, &headers, chunks.collect())
}

fn ok() -> Canned {
    let events = [MESSAGE_START, MESSAGE_DELTA].concat();
    let headers = [("content-type", "text/event-stream")];
    Canned::new(200, &headers, vec![events.into_bytes()])
}

fn rewrite(gateway: &TestGateway, config: &str) {
    std::fs::write(gateway.home.path().join("config.toml"), config).unwrap();
}

/// One request written by hand to the admin socket: the status and the body.
async fn admin(gateway: &TestGateway, method: &str, target: &str, body: &str) -> (u16, String) {
    admin_at(gateway.home.path(), method, target, body).await
}

async fn admin_at(home: &Path, method: &str, target: &str, body: &str) -> (u16, String) {
    let path = home.join("admin.sock");
    let mut stream = UnixStream::connect(path).await.unwrap();
    let request = format!(
        "{method} {target} HTTP/1.1\r\nhost: torii\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let status = reply.split(' ').nth(1).unwrap().parse().unwrap();
    let body = reply.split_once("\r\n\r\n").unwrap().1.to_string();
    (status, body)
}

/// Writes `config` and reloads it, which must succeed.
async fn reload(gateway: &TestGateway, config: &str) -> Changes {
    rewrite(gateway, config);
    let (status, body) = admin(gateway, "POST", "/reload", "").await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn send(gateway: &TestGateway, key: &str, provider: &str) -> reqwest::Response {
    client()
        .post(gateway.url(&format!("/p/{provider}/v1/messages")))
        .header("x-api-key", key)
        .body("{}")
        .send()
        .await
        .unwrap()
}

/// Sends a request, reads its whole reply and returns the status.
async fn call(gateway: &TestGateway, key: &str, provider: &str) -> u16 {
    let reply = send(gateway, key, provider).await;
    let status = reply.status().as_u16();
    reply.bytes().await.unwrap();
    status
}

/// Reads from `stream` up to and with `end`, and no further.
async fn read_until(stream: &mut (impl AsyncRead + Unpin), end: &str) -> String {
    let mut read = Vec::new();
    while !read.ends_with(end.as_bytes()) {
        let byte = stream.read_u8().await;
        let so_far = String::from_utf8_lossy(&read);
        read.push(byte.unwrap_or_else(|error| panic!("{error} after {so_far}")));
    }
    String::from_utf8(read).unwrap()
}

/// One reply that declares its length, read off a connection that stays open.
async fn whole_reply(stream: &mut TcpStream) -> String {
    let head = read_until(stream, "\r\n\r\n").await;
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .expect("no length");
    let mut body = vec![0; length.parse().unwrap()];
    stream.read_exact(&mut body).await.unwrap();
    head + &String::from_utf8(body).unwrap()
}

#[tokio::test]
async fn a_new_provider_works_after_a_reload() {
    let (first, second) = (FakeUpstream::start().await, FakeUpstream::start().await);
    let before = provider("prov", &first, 1);
    let gateway = TestGateway::start(&before).await;
    let key = gateway.key("caller").await;
    let account = r#"{"provider":"late","name":"one","secret":"sk-late"}"#;
    let address = gateway.base.strip_prefix("http://").unwrap();
    let head = format!(
        "POST /p/late/v1/messages HTTP/1.1\r\nhost: {address}\r\n\
         x-api-key: {key}\r\ncontent-length: 2\r\n"
    );
    // Both requests go over this one connection.
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!("{head}\r\n{{}}");
    stream.write_all(request.as_bytes()).await.unwrap();
    let missing = whole_reply(&mut stream).await;
    assert!(missing.starts_with("HTTP/1.1 404 "), "{missing}");
    assert!(missing.contains("no such provider"), "{missing}");
    assert_eq!(admin(&gateway, "POST", "/accounts", account).await.0, 404);

    let after = before.clone() + &provider("late", &second, 1);
    let changes = reload(&gateway, &after).await;

    assert_eq!(changes.added, ["late"]);
    let (status, body) = admin(&gateway, "POST", "/accounts", account).await;
    assert_eq!(status, 200, "{body}");
    second.enqueue(ok());
    let request = format!("{head}connection: close\r\n\r\n{{}}");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert_eq!(second.seen().len(), 1);
}

/// What `serve` is built with: the file it started from is the one it reloads.
#[tokio::test]
async fn the_served_gateway_reloads_its_own_file() {
    let home = tempfile::TempDir::new().unwrap();
    let file = home.path().join("config.toml");
    std::fs::write(&file, ANY_PORT).unwrap();
    give_key(home.path());
    let db = TestDb::new(home.path()).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (server, address) = serve_listening(setup(home.path(), &db), async move {
        stopped.await.ok();
    })
    .await;
    let key = db.store().await.create_key("caller", None).await.unwrap().1;
    let head = format!(
        "POST /p/late/v1/messages HTTP/1.1\r\nhost: {address}\r\n\
         x-api-key: {key}\r\ncontent-length: 0\r\n\r\n"
    );
    // Both requests go over this one connection.
    let mut stream = TcpStream::connect(&address).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    let missing = whole_reply(&mut stream).await;
    assert!(missing.starts_with("HTTP/1.1 404 "), "{missing}");

    let late = "[providers.late]\nbase_url = \"https://late.test\"";
    std::fs::write(&file, format!("{ANY_PORT}\n{late}")).unwrap();
    let (status, body) = admin_at(home.path(), "POST", "/reload", "").await;

    assert_eq!(status, 200, "{body}");
    stream.write_all(head.as_bytes()).await.unwrap();
    // Found now, and there is no account to send it to.
    let found = whole_reply(&mut stream).await;
    assert!(found.starts_with("HTTP/1.1 503 "), "{found}");
    drop(stream);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// The status, and the account secret the request was answered with.
async fn answered(
    gateway: &TestGateway,
    upstream: &FakeUpstream,
    key: &str,
    session: Option<&str>,
) -> (u16, String) {
    let mut request = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", key)
        .body("{}");
    if let Some(session) = session {
        request = request.header("x-session-id", session);
    }
    let reply = request.send().await.unwrap();
    let status = reply.status().as_u16();
    reply.bytes().await.unwrap();
    let seen = upstream.seen();
    (status, seen.last().unwrap().values("x-api-key").join(","))
}

#[tokio::test]
async fn rests_and_sessions_survive_a_reload() {
    let (first, second) = (FakeUpstream::start().await, FakeUpstream::start().await);
    let gateway = TestGateway::start(&provider("prov", &first, 1)).await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    let two = (200, "sk-two".to_string());
    first.enqueue(Canned::new(429, &[], vec![]));
    assert_eq!(answered(&gateway, &first, &key, Some("S")).await, two);

    reload(&gateway, &provider("prov", &second, 2)).await;

    // `one` still rests.
    assert_eq!(answered(&gateway, &second, &key, None).await, two);
    gateway.clock.advance(Duration::from_secs(301));
    // And the session is still on `two` once `one` is back.
    assert_eq!(answered(&gateway, &second, &key, Some("S")).await, two);
    let one = (200, "sk-one".to_string());
    assert_eq!(answered(&gateway, &second, &key, None).await, one);
}

#[tokio::test]
async fn a_reload_of_a_stop_setting_is_in_use() {
    let upstream = FakeUpstream::start().await;
    let before = provider("prov", &upstream, 1);
    let gateway = TestGateway::start(&before).await;
    let after = format!("{before}[stop]\nwait_secs = 4\nfinish_secs = 12");

    let changes = reload(&gateway, &after).await;

    assert_eq!(changes.settings, ["stop"]);
    let stop = gateway.live.current().stop;
    assert_eq!(stop.wait, Duration::from_secs(4));
    assert_eq!(stop.finish, Duration::from_secs(12));
}

#[tokio::test]
async fn a_refused_stop_setting_leaves_the_old_ones_in_use() {
    let upstream = FakeUpstream::start().await;
    let before = provider("prov", &upstream, 1);
    let gateway = TestGateway::start(&before).await;
    reload(&gateway, &format!("{before}[stop]\nfinish_secs = 12")).await;
    let old = gateway.live.current().stop;

    rewrite(&gateway, &format!("{before}[stop]\nfinish_secs = 0"));
    let (status, body) = admin(&gateway, "POST", "/reload", "").await;

    assert_eq!(status, 400, "{body}");
    assert!(body.contains("stop.finish_secs"), "{body}");
    assert_eq!(old.finish, Duration::from_secs(12));
    assert_eq!(gateway.live.current().stop, old);
}

#[tokio::test]
async fn a_refused_reload_changes_nothing() {
    let upstream = FakeUpstream::start().await;
    let before = provider("prov", &upstream, 1);
    let gateway = TestGateway::start(&before).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    let listen = format!(
        "listen = \"127.0.0.1:9\"\n{}",
        provider("late", &upstream, 1)
    );
    let refused = [
        (400, "[providers.prov]\nbase_url = \"zz-value".to_string()),
        (
            400,
            "[providers.prov]\nbase_url = \"ftp://zz-value\"".to_string(),
        ),
        (409, listen),
        (400, "#".repeat((1 << 20) + 1)),
    ];

    for (expected, config) in refused {
        rewrite(&gateway, &config);

        let (status, body) = admin(&gateway, "POST", "/reload", "").await;

        assert_eq!(status, expected, "{body}");
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        let message = body["error"].as_str().unwrap();
        assert!(!message.contains("zz-value"), "{message}");
        if expected == 409 {
            assert_eq!(
                message,
                "`listen` was changed, which needs a restart; nothing was applied"
            );
        }
        upstream.enqueue(ok());
        assert_eq!(call(&gateway, &key, "prov").await, 200);
        assert_eq!(call(&gateway, &key, "late").await, 404);
    }
    assert_eq!(upstream.seen().len(), 4);
}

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

#[tokio::test]
async fn a_reload_is_logged_once() {
    // Only this thread is captured; the test runtime runs everything on it.
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // test's thread could be cached as disabled; a second one prevents that.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let upstream = FakeUpstream::start().await;
    let [a, b, c] = ["a", "b", "c"].map(|id| provider(id, &upstream, 1));
    let gateway = TestGateway::start(&(a + &b)).await;
    let lines = || {
        let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        let about_config = log.lines().filter(|line| line.contains("config"));
        about_config.map(String::from).collect::<Vec<_>>()
    };

    reload(&gateway, &(provider("b", &upstream, 2) + &c)).await;

    let taken = lines();
    assert_eq!(taken.len(), 1, "{taken:?}");
    assert!(taken[0].contains(" INFO "), "{taken:?}");
    let said = "config reloaded added=1 changed=1 removed=1 by=\"cli\"";
    assert!(taken[0].ends_with(said), "{taken:?}");

    rewrite(&gateway, "listen = \"127.0.0.1:9\"");
    assert_eq!(admin(&gateway, "POST", "/reload", "").await.0, 409);

    let refused = lines().split_off(1);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains(" WARN "), "{refused:?}");
    let error = "`listen` was changed, which needs a restart; nothing was applied";
    assert!(refused[0].contains(error), "{refused:?}");

    rewrite(&gateway, "[providers.a]\nbase_url = \"ftp://zz-value\"");
    assert_eq!(admin(&gateway, "POST", "/reload", "").await.0, 400);

    let broken = lines().split_off(2);
    assert_eq!(broken.len(), 1, "{broken:?}");
    assert!(broken[0].contains(" WARN "), "{broken:?}");
    let error = "provider `a`: `base_url` must use http or https";
    assert!(broken[0].contains(error), "{broken:?}");
    assert!(!broken[0].contains("zz-value"), "{broken:?}");
}
