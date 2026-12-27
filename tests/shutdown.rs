//! What a shutdown does to replies still in flight.

mod common;

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

use common::{Canned, Cell, FakeUpstream, TestDb, setup, torii_serve};
use torii::secret::MasterKey;
use torii::serve;
use torii::store::GroupBy;

/// A home with one provider at `upstream`, one account and one key.
struct Prepared {
    home: tempfile::TempDir,
    address: String,
    key: String,
    db: TestDb,
}

impl Prepared {
    /// `torii serve` as a process of its own, on the same database.
    fn command(&self) -> Command {
        let mut command = torii_serve(self.home.path());
        command.envs(self.db.envs());
        command
    }
}

async fn prepare(upstream: &FakeUpstream) -> Prepared {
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
    let db = TestDb::new(home.path()).await;
    let store = db.store().await;
    store
        .add_account("prov", "one", &master.seal(b"sk-real"))
        .await
        .unwrap();
    let key = store.create_key("caller", None).await.unwrap().1;
    Prepared {
        home,
        address,
        key,
        db,
    }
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
    let prepared = prepare(&upstream).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(
        setup(prepared.home.path(), &prepared.db),
        async move {
            stopped.await.ok();
        },
    ));
    let _reply = stalled_reply(&upstream, &prepared).await;

    stop.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), server).await;

    ended.expect("serve did not return").unwrap().unwrap();
    let store = prepared.db.store().await;
    let rows = store.report(GroupBy::Key, UNIX_EPOCH).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].totals.requests, 1);
    let completed = prepared.db.rows("SELECT completed FROM ledger").await;
    assert_eq!(completed, [[Cell::Int(0)]]);
}

#[tokio::test]
async fn a_row_held_up_by_a_lock_is_stored_before_serve_returns() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(
        setup(prepared.home.path(), &prepared.db),
        async move {
            stopped.await.ok();
        },
    ));
    let _reply = stalled_reply(&upstream, &prepared).await;
    let held = prepared.db.hold_ledger().await;

    stop.send(()).unwrap();
    // Past the drain of 3 s, which ends the reply and so records its row.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let waiting = !server.is_finished();
    held.release().await;
    let ended = tokio::time::timeout(Duration::from_secs(5), server).await;

    ended.expect("serve did not return").unwrap().unwrap();
    assert!(waiting, "serve returned with a row not stored");
    let rows = prepared.db.rows("SELECT COUNT(*) FROM ledger").await;
    assert_eq!(rows, [[Cell::Int(1)]]);
}

#[tokio::test]
async fn rows_that_cannot_be_stored_at_shutdown_are_logged() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream).await;
    let log = prepared.home.path().join("log");
    let mut child = prepared
        .command()
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let _reply = stalled_reply(&upstream, &prepared).await;
    let held = prepared.db.hold_ledger().await;

    signal(&child);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The second ends the drain, and with it the reply.
    signal(&child);
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() && started.elapsed() < Duration::from_secs(9) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let ended = child.try_wait().unwrap();
    child.kill().ok();
    child.wait().unwrap();

    assert!(ended.is_some_and(|status| status.success()), "{ended:?}");
    let log = std::fs::read_to_string(log).unwrap();
    let count = |text: &str| log.lines().filter(|line| line.contains(text)).count();
    assert_eq!(
        count("stopping before all usage rows were stored"),
        1,
        "{log}"
    );
    assert_eq!(count("cannot store usage rows"), 1, "{log}");
    assert!(log.contains("lost=1"), "{log}");
    held.release().await;
}

fn signal(child: &Child) {
    let id = child.id().to_string();
    let status = Command::new("kill").args(["-TERM", &id]).status().unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn the_command_ends_the_drain_on_a_second_signal() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream).await;
    let mut child = prepared.command().stderr(Stdio::null()).spawn().unwrap();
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
