//! Requests that are under way when a reload comes.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use torii::live::ChangedProvider;

use crate::common::{Cell, FakeUpstream, TestGateway};
use crate::{
    MESSAGE_DELTA, MESSAGE_START, admin, call, ok, provider, read_until, reload, send, streamed,
};

/// Ten tokens at one USD each.
const OLD_COST: f64 = 10.0;
const NEW_COST: f64 = 20.0;

/// The rest of a reply whose first chunk has been read.
async fn rest(mut reply: reqwest::Response) -> Vec<u8> {
    let mut rest = Vec::new();
    while let Some(chunk) = reply.chunk().await.unwrap() {
        rest.extend_from_slice(&chunk);
    }
    rest
}

async fn costs(gateway: &TestGateway) -> Vec<Option<f64>> {
    assert!(gateway.store.flush(Duration::from_secs(10)).await);
    let rows = gateway
        .db
        .rows("SELECT cost_usd FROM ledger ORDER BY id")
        .await;
    rows.iter().map(|row: &Vec<Cell>| row[0].real()).collect()
}

#[tokio::test]
async fn a_stream_runs_through_a_reload() {
    let (first, second) = (FakeUpstream::start().await, FakeUpstream::start().await);
    let gateway = TestGateway::start(&provider("prov", &first, 1)).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    let resume = first.enqueue_paused(streamed());
    let mut reply = send(&gateway, &key, "prov").await;
    assert_eq!(reply.chunk().await.unwrap().unwrap(), MESSAGE_START);

    let changes = reload(&gateway, &provider("prov", &second, 2)).await;
    resume.send(()).unwrap();

    let expected = ChangedProvider {
        id: "prov".to_string(),
        settings: vec!["base_url".to_string(), "prices".to_string()],
    };
    assert_eq!(changes.changed, [expected]);
    assert_eq!(rest(reply).await, MESSAGE_DELTA.as_bytes());
    assert_eq!(costs(&gateway).await, [Some(OLD_COST)]);
    second.enqueue(ok());
    assert_eq!(call(&gateway, &key, "prov").await, 200);
    assert_eq!((first.seen().len(), second.seen().len()), (1, 1));
    assert_eq!(costs(&gateway).await, [Some(OLD_COST), Some(NEW_COST)]);
}

/// Sends a request up to its body and waits until the gateway asks for that,
/// which it does with the request admitted and its provider looked up.
pub(crate) async fn awaiting_body(gateway: &TestGateway, key: &str) -> TcpStream {
    awaiting_body_with(gateway, key, "").await
}

/// `awaiting_body` with further header lines, each ending in a line break.
pub(crate) async fn awaiting_body_with(
    gateway: &TestGateway,
    key: &str,
    headers: &str,
) -> TcpStream {
    let address = gateway.base.strip_prefix("http://").unwrap();
    let head = format!(
        "POST /p/prov/v1/messages HTTP/1.1\r\nhost: {address}\r\n\
         x-api-key: {key}\r\ncontent-length: 2\r\nexpect: 100-continue\r\n\
         connection: close\r\n{headers}\r\n"
    );
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    let asked = read_until(&mut stream, "\r\n\r\n").await;
    assert!(asked.starts_with("HTTP/1.1 100 "), "{asked}");
    stream
}

/// Sends the body and returns the reply's status.
pub(crate) async fn finish_body(mut stream: TcpStream) -> u16 {
    stream.write_all(b"{}").await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    reply.split(' ').nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn a_waiting_request_keeps_its_config() {
    let (first, second) = (FakeUpstream::start().await, FakeUpstream::start().await);
    let before = provider("prov", &first, 1);
    let after = provider("prov", &second, 2);
    let gateway = TestGateway::start(&before).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;

    first.enqueue(ok());
    let waiting = awaiting_body(&gateway, &key).await;
    reload(&gateway, &after).await;
    assert_eq!(finish_body(waiting).await, 200);

    assert_eq!((first.seen().len(), second.seen().len()), (1, 0));
    assert_eq!(costs(&gateway).await, [Some(OLD_COST)]);

    // Held before its provider is looked up: a server only, as SQLite holds no
    // reader back.
    if !gateway.db.is_postgres() {
        return;
    }
    reload(&gateway, &before).await;
    first.enqueue(ok());
    let mut held = gateway.db.hold_writes("gateway_keys").await;
    held.execute("LOCK TABLE gateway_keys IN ACCESS EXCLUSIVE MODE")
        .await;
    let meanwhile = async {
        gateway.db.until_waiting("gateway_keys", 1).await;
        reload(&gateway, &after).await;
        held.release().await;
    };

    let (status, ()) = tokio::join!(call(&gateway, &key, "prov"), meanwhile);

    assert_eq!(status, 200);
    assert_eq!((first.seen().len(), second.seen().len()), (2, 0));
    assert_eq!(costs(&gateway).await, [Some(OLD_COST), Some(OLD_COST)]);
}

/// The accounts, keys and projects, as the operator sees them, but for when a
/// key was last used.
async fn listed(gateway: &TestGateway) -> Vec<String> {
    let mut listed = Vec::new();
    for target in ["/accounts", "/keys", "/projects"] {
        let (status, body) = admin(gateway, "GET", target, "").await;
        assert_eq!(status, 200, "{body}");
        let mut rows: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
        for row in &mut rows {
            row.as_object_mut().unwrap().remove("last_used");
        }
        listed.push(serde_json::to_string(&rows).unwrap());
    }
    listed
}

#[tokio::test]
async fn a_removed_provider_ends_no_stream_and_loses_nothing() {
    let upstream = FakeUpstream::start().await;
    let both = provider("prov", &upstream, 1) + &provider("other", &upstream, 1);
    let gateway = TestGateway::start(&both).await;
    gateway.account("prov", "one", "sk-one").await;
    let made = r#"{"name":"team","providers":["prov"]}"#;
    assert_eq!(admin(&gateway, "POST", "/projects", made).await.0, 200);
    let key = gateway.key_in("team", "caller", Some(&["prov"])).await;
    let before = listed(&gateway).await;
    let resume = upstream.enqueue_paused(streamed());
    let mut reply = send(&gateway, &key, "prov").await;
    assert_eq!(reply.chunk().await.unwrap().unwrap(), MESSAGE_START);

    let changes = reload(&gateway, &provider("other", &upstream, 1)).await;
    resume.send(()).unwrap();

    assert_eq!(changes.removed, ["prov"]);
    assert_eq!(rest(reply).await, MESSAGE_DELTA.as_bytes());
    assert_eq!(costs(&gateway).await, [Some(OLD_COST)]);
    let refused = send(&gateway, &key, "prov").await;
    assert_eq!(refused.status(), 404);
    assert!(refused.text().await.unwrap().contains("no such provider"));
    assert_eq!(listed(&gateway).await, before);
    reload(&gateway, &both).await;
    upstream.enqueue(ok());
    assert_eq!(call(&gateway, &key, "prov").await, 200);
}

/// The change is admitted by the config it arrived under, which had the
/// provider, though its body comes after a reload that removed it.
#[tokio::test]
async fn an_admin_change_under_way_keeps_its_config() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&provider("prov", &upstream, 1)).await;
    let body = r#"{"provider":"prov","name":"one","secret":"sk-one"}"#;
    let path = gateway.home.path().join("admin.sock");
    let mut stream = UnixStream::connect(path).await.unwrap();
    let head = format!(
        "POST /accounts HTTP/1.1\r\nhost: torii\r\ncontent-length: {}\r\n\
         expect: 100-continue\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let asked = read_until(&mut stream, "\r\n\r\n").await;
    assert!(asked.starts_with("HTTP/1.1 100 "), "{asked}");

    reload(&gateway, "").await;
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();

    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert_eq!(admin(&gateway, "POST", "/accounts", body).await.0, 404);
}
