//! What a shutdown does to replies still in flight.

mod common;

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

use common::{Canned, FakeUpstream};
use torii::paths::Home;
use torii::secret::MasterKey;
use torii::serve;
use torii::store::{GroupBy, Store};

/// A home with one provider at `upstream`, one account and one key.
struct Prepared {
    home: tempfile::TempDir,
    address: String,
    key: String,
}

fn prepare(upstream: &FakeUpstream) -> Prepared {
    let home = tempfile::TempDir::new().unwrap();
    let address = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    };
    let config = format!(
        "listen = \"{address}\"\n[providers.prov]\nbase_url = \"http://{}\"",
        upstream.addr
    );
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let master = MasterKey::load_or_create(&home.path().join("master.key")).unwrap();
    let store = Store::open(&home.path().join("gateway.db")).unwrap();
    store
        .add_account("prov", "one", &master.seal(b"sk-real"))
        .unwrap();
    let key = store.create_key("caller", None).unwrap().1;
    Prepared { home, address, key }
}

/// Sends a request whose reply gives one chunk and then nothing, and returns
/// the reply once that chunk has arrived.
async fn stalled_reply(upstream: &FakeUpstream, prepared: &Prepared) -> reqwest::Response {
    upstream.enqueue_hanging(Canned::new(200, &[], vec![b"first".to_vec()]));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/healthz", prepared.address);
    for _ in 0..500 {
        if client.get(&url).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut reply = client
        .post(format!("http://{}/p/prov/v1/messages", prepared.address))
        .header("x-api-key", &prepared.key)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(reply.chunk().await.unwrap().unwrap(), "first");
    reply
}

#[tokio::test]
async fn shutdown_with_a_stalled_stream_still_writes_its_ledger_row() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream);
    let home = Home {
        dir: prepared.home.path().to_path_buf(),
    };
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(home, async move {
        stopped.await.ok();
    }));
    let _reply = stalled_reply(&upstream, &prepared).await;

    stop.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), server).await;

    ended.expect("serve did not return").unwrap().unwrap();
    let store = Store::open(&prepared.home.path().join("gateway.db")).unwrap();
    let rows = store.report(GroupBy::Key, UNIX_EPOCH).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].totals.requests, 1);
    let db = rusqlite::Connection::open(prepared.home.path().join("gateway.db")).unwrap();
    let completed: bool = db
        .query_row("SELECT completed FROM ledger", [], |row| row.get(0))
        .unwrap();
    assert!(!completed);
}

fn signal(child: &Child) {
    let id = child.id().to_string();
    let status = Command::new("kill").args(["-TERM", &id]).status().unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn the_command_ends_the_drain_on_a_second_signal() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream);
    let mut child = Command::new(env!("CARGO_BIN_EXE_torii"))
        .arg("serve")
        .env("TORII_HOME", prepared.home.path())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _reply = stalled_reply(&upstream, &prepared).await;

    signal(&child);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let draining = child.try_wait().unwrap().is_none();
    signal(&child);
    let second = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if second.elapsed() > Duration::from_secs(8) {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let took = second.elapsed();
    child.kill().ok();
    child.wait().unwrap();

    assert!(draining, "the first signal did not drain");
    assert!(status.is_some_and(|status| status.success()), "{status:?}");
    assert!(took < Duration::from_millis(1500), "{took:?}");
}
