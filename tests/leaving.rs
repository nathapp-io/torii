//! A stop seen from outside, and the readiness probe callers use.

mod common;

use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

use common::{ANY_PORT, Canned, FakeUpstream, Served, TestDb, TestGateway, torii, torii_serve};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use torii::secret::MasterKey;

/// A home with one provider at `upstream`, one account and one key.
struct Prepared {
    home: tempfile::TempDir,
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

/// The config: the caller's port, the `[stop]` table as given, one provider.
fn config(upstream: &FakeUpstream, stop: &str) -> String {
    format!(
        "{ANY_PORT}\n{stop}\n[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    )
}

async fn prepare(upstream: &FakeUpstream, stop: &str) -> Prepared {
    let home = tempfile::TempDir::new().unwrap();
    std::fs::write(home.path().join("config.toml"), config(upstream, stop)).unwrap();
    let master = MasterKey::load_or_create(&home.path().join("master.key")).unwrap();
    let db = TestDb::new(home.path()).await;
    let store = db.store().await;
    db.add_account("prov", "one", &master.seal(b"sk-real"))
        .await;
    let key = store.create_key("caller", None).await.unwrap().1;
    Prepared { home, key, db }
}

fn signal(child: &Child, name: &str) {
    let id = child.id().to_string();
    let sent = Command::new("kill").args([name, &id]).status().unwrap();
    assert!(sent.success());
}

/// A client for one short exchange on a connection of its own.
fn probe() -> reqwest::Client {
    let client = reqwest::Client::builder().no_proxy();
    client.timeout(Duration::from_secs(2)).build().unwrap()
}

/// `GET /readyz` on a new connection, without a key.
async fn readyz(address: &str) -> (u16, String) {
    let url = format!("http://{address}/readyz");
    let reply = probe().get(url).send().await.unwrap();
    (reply.status().as_u16(), reply.text().await.unwrap())
}

/// Waits until the gateway says it is leaving, and returns the body.
async fn leaving(address: &str, by: Instant) -> String {
    loop {
        if let Ok(reply) = probe().get(format!("http://{address}/readyz")).send().await {
            let status = reply.status().as_u16();
            let body = reply.text().await.unwrap();
            if status == 503 {
                return body;
            }
        }
        assert!(Instant::now() < by, "still not leaving");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits for `child` to end, or returns `None` at the deadline.
async fn wait_exit(child: &mut Child, within: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Sends a request whose reply gives `first` and then stays open.
async fn hanging_reply(
    upstream: &FakeUpstream,
    prepared: &Prepared,
    address: &str,
) -> reqwest::Response {
    upstream.enqueue_hanging(Canned::new(200, &[], vec![b"first".to_vec()]));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut reply = client
        .post(format!("http://{address}/p/prov/v1/messages"))
        .header("x-api-key", &prepared.key)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(reply.chunk().await.unwrap().unwrap(), "first");
    reply
}
#[tokio::test]
async fn a_sigterm_with_wait_answers_readyz_stopping_on_a_new_connection() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nwait_secs = 2").await;
    let mut served = Served::start(&mut prepared.command());
    signal(&served.child, "-TERM");

    let body = leaving(
        &served.address,
        Instant::now() + Duration::from_millis(1500),
    )
    .await;

    assert_eq!(body, "stopping");
    served.stop();
}
#[tokio::test]
async fn readyz_without_a_key_answers_ready_before_any_signal() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "").await;
    let mut served = Served::start(&mut prepared.command());

    let answer = readyz(&served.address).await;

    assert_eq!(answer, (200, "ready".to_string()));
    served.stop();
}
#[tokio::test]
async fn a_request_with_a_valid_key_after_sigterm_is_forwarded() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nwait_secs = 2").await;
    let mut served = Served::start(&mut prepared.command());
    upstream.enqueue(Canned::new(202, &[], vec![b"from provider".to_vec()]));
    signal(&served.child, "-TERM");
    let body = leaving(
        &served.address,
        Instant::now() + Duration::from_millis(1500),
    )
    .await;
    assert_eq!(body, "stopping");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let reply = client
        .post(format!("http://{}/p/prov/v1/messages", served.address))
        .header("x-api-key", &prepared.key)
        .body("{}")
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status().as_u16(), 202);
    assert_eq!(reply.text().await.unwrap(), "from provider");
    assert_eq!(upstream.seen().len(), 1);
    served.stop();
}
#[tokio::test]
async fn a_reply_sent_after_sigterm_carries_connection_close() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nwait_secs = 2").await;
    let mut served = Served::start(&mut prepared.command());
    upstream.enqueue(Canned::new(200, &[], vec![b"ok".to_vec()]));
    signal(&served.child, "-TERM");
    let body = leaving(
        &served.address,
        Instant::now() + Duration::from_millis(1500),
    )
    .await;
    assert_eq!(body, "stopping");
    // With no `connection` header of its own, the reply's is the gateway's.
    let request = format!(
        "POST /p/prov/v1/messages HTTP/1.1\r\nhost: {}\r\nx-api-key: {}\r\n\
         content-length: 2\r\n\r\n{{}}",
        served.address, prepared.key
    );
    let mut stream = TcpStream::connect(&served.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut reply))
        .await
        .expect("the gateway did not close the connection")
        .unwrap();
    let head = reply.split("\r\n\r\n").next().unwrap().to_ascii_lowercase();

    assert!(head.starts_with("http/1.1 200 "), "{reply}");
    assert!(head.contains("connection: close"), "{reply}");
    served.stop();
}
#[tokio::test]
async fn a_new_connection_after_the_wait_is_refused_while_a_reply_is_still_open() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nwait_secs = 2").await;
    let mut served = Served::start(&mut prepared.command());
    let mut reply = hanging_reply(&upstream, &prepared, &served.address).await;

    signal(&served.child, "-TERM");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let connect = tokio::time::timeout(Duration::from_secs(1), TcpStream::connect(&served.address));
    let connected = connect
        .await
        .expect("a connection was left waiting")
        .is_ok();
    let more = tokio::time::timeout(Duration::from_millis(100), reply.chunk()).await;

    assert!(!connected, "the port still takes connections");
    // The reply that began before the signal is still open.
    assert!(more.is_err(), "the reply ended");
    assert_eq!(upstream.abandoned(), 0);
    served.stop();
}
#[tokio::test]
async fn a_streamed_reply_ending_four_seconds_after_sigterm_is_whole() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nfinish_secs = 6").await;
    let mut served = Served::start(&mut prepared.command());
    let chunks = vec![b"first".to_vec(), b"second".to_vec()];
    let resume = upstream.enqueue_paused(Canned::new(
        200,
        &[("content-type", "text/event-stream")],
        chunks,
    ));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut reply = client
        .post(format!("http://{}/p/prov/v1/messages", served.address))
        .header("x-api-key", &prepared.key)
        .body("{}")
        .send()
        .await
        .unwrap();
    let mut whole = reply.chunk().await.unwrap().unwrap().to_vec();
    signal(&served.child, "-TERM");
    tokio::time::sleep(Duration::from_secs(4)).await;
    let _ = resume.send(());
    while let Some(chunk) = reply.chunk().await.unwrap() {
        whole.extend_from_slice(&chunk);
    }

    assert_eq!(whole, b"firstsecond");
    served.stop();
}
#[tokio::test]
async fn finish_secs_one_drops_a_reply_that_never_ends_and_exits_zero() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nfinish_secs = 1").await;
    let mut served = Served::start(&mut prepared.command());
    let reply = hanging_reply(&upstream, &prepared, &served.address).await;

    let started = Instant::now();
    signal(&served.child, "-TERM");
    let status = wait_exit(&mut served.child, Duration::from_secs(4)).await;
    let took = started.elapsed();

    assert!(status.is_some_and(|status| status.success()), "{status:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
    // The default drain of 3 seconds was not the one used.
    assert!(took < Duration::from_millis(2500), "{took:?}");
    drop(reply);
    let deadline = Instant::now() + Duration::from_secs(2);
    while upstream.abandoned() == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(upstream.abandoned(), 1);
    served.stop();
}
/// A gateway that gives callers' replies one second, with a sign-in half sent to
/// its web UI.
async fn half_a_sign_in(upstream: &FakeUpstream) -> (Prepared, Served, TcpStream) {
    let config = "[stop]\nfinish_secs = 1\n[ui]\nenabled = true\nlisten = \"127.0.0.1:0\"";
    let prepared = prepare(upstream, config).await;
    let served = Served::start(&mut prepared.command());
    let log = served.log_so_far();
    let (_, ui) = log.split_once("web UI open address=").expect("no UI");
    let ui = ui.split_whitespace().next().unwrap();
    let mut page = TcpStream::connect(ui).await.unwrap();
    let head = format!(
        "POST /login HTTP/1.1\r\nHost: {ui}\r\nOrigin: http://{ui}\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 6\r\n\r\ncod"
    );
    page.write_all(head.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    (prepared, served, page)
}

/// The web UI gives its own connections 3 seconds, however short the time of the
/// callers' replies is.
#[tokio::test]
async fn finish_secs_one_leaves_the_web_ui_its_own_time() {
    let upstream = FakeUpstream::start().await;
    let (_prepared, mut served, mut page) = half_a_sign_in(&upstream).await;

    signal(&served.child, "-TERM");
    tokio::time::sleep(Duration::from_millis(1800)).await;
    page.write_all(b"e=x").await.unwrap();
    let mut reply = Vec::new();
    let read = page.read_to_end(&mut reply);
    let read = tokio::time::timeout(Duration::from_secs(2), read).await;

    let reply = String::from_utf8_lossy(&reply);
    assert!(reply.starts_with("HTTP/1.1 "), "{read:?}: {reply}");
    let status = wait_exit(&mut served.child, Duration::from_secs(3)).await;
    assert!(status.is_some_and(|status| status.success()), "{status:?}");
    served.stop();
}

#[tokio::test]
async fn a_second_sigterm_ends_the_time_of_the_web_ui() {
    let upstream = FakeUpstream::start().await;
    let (_prepared, mut served, _page) = half_a_sign_in(&upstream).await;

    let started = Instant::now();
    signal(&served.child, "-TERM");
    // Past the second that callers' replies have.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(
        served.child.try_wait().unwrap().is_none(),
        "it did not wait"
    );
    signal(&served.child, "-TERM");
    let status = wait_exit(&mut served.child, Duration::from_secs(3)).await;

    assert!(status.is_some_and(|status| status.success()), "{status:?}");
    assert!(
        started.elapsed() < Duration::from_millis(2600),
        "{started:?}"
    );
    served.stop();
}

#[tokio::test]
async fn a_second_sigterm_during_the_wait_ends_the_process_promptly() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nwait_secs = 30").await;
    let mut served = Served::start(&mut prepared.command());

    signal(&served.child, "-TERM");
    let body = leaving(&served.address, Instant::now() + Duration::from_secs(2)).await;
    assert_eq!(body, "stopping");
    assert!(
        served.child.try_wait().unwrap().is_none(),
        "the first signal ended it"
    );
    let started = Instant::now();
    signal(&served.child, "-TERM");
    let status = wait_exit(&mut served.child, Duration::from_secs(2)).await;
    let took = started.elapsed();

    assert!(status.is_some_and(|status| status.success()), "{status:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    served.stop();
}
#[tokio::test]
async fn a_reloaded_stop_table_sets_the_wait_of_the_stop_that_follows() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nwait_secs = 0").await;
    let mut served = Served::start(&mut prepared.command());
    let path = prepared.home.path().join("config.toml");
    std::fs::write(&path, config(&upstream, "[stop]\nwait_secs = 2")).unwrap();

    let ran = torii(prepared.home.path()).arg("reload").output().unwrap();
    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "settings: stop\n");
    signal(&served.child, "-TERM");
    let body = leaving(
        &served.address,
        Instant::now() + Duration::from_millis(1500),
    )
    .await;

    assert_eq!(body, "stopping");
    served.stop();
}
#[tokio::test]
async fn readyz_answers_ready_while_the_database_cannot_be_reached() {
    let upstream = FakeUpstream::start().await;
    let configured = config(&upstream, "");
    let Some((gateway, link)) = TestGateway::start_through_link(&configured).await else {
        return;
    };
    link.cut();
    // The gateway answers a request that reads its database with 503.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let refused = tokio::time::timeout(Duration::from_secs(6), async {
        client
            .post(gateway.url("/p/prov/v1/messages"))
            // In the form of a key, or the database would not be asked.
            .header("x-api-key", format!("torii_{}", "a".repeat(43)))
            .body("{}")
            .send()
            .await
    })
    .await
    .expect("the gateway did not answer")
    .unwrap();
    assert_eq!(refused.status().as_u16(), 503);
    refused.bytes().await.unwrap();

    let reply = probe().get(gateway.url("/readyz")).send().await.unwrap();

    assert_eq!(reply.status().as_u16(), 200);
    assert_eq!(reply.text().await.unwrap(), "ready");
}
#[tokio::test]
async fn torii_status_succeeds_while_the_gateway_waits_to_stop() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nwait_secs = 10").await;
    let mut served = Served::start(&mut prepared.command());

    signal(&served.child, "-TERM");
    let body = leaving(&served.address, Instant::now() + Duration::from_secs(2)).await;
    assert_eq!(body, "stopping");
    let ran = torii(prepared.home.path()).arg("status").output().unwrap();

    assert!(ran.status.success(), "{ran:?}");
    let stdout = String::from_utf8_lossy(&ran.stdout);
    assert!(stdout.contains("one"), "{stdout}");
    served.stop();
}
#[tokio::test]
async fn healthz_answers_ok_while_the_gateway_waits_to_stop() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "[stop]\nwait_secs = 10").await;
    let mut served = Served::start(&mut prepared.command());

    signal(&served.child, "-TERM");
    let body = leaving(&served.address, Instant::now() + Duration::from_secs(2)).await;
    assert_eq!(body, "stopping");
    let reply = probe()
        .get(format!("http://{}/healthz", served.address))
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status().as_u16(), 200);
    assert_eq!(reply.text().await.unwrap(), "ok");
    served.stop();
}
#[tokio::test]
async fn readyz_answered_ready_adds_no_line_to_the_log() {
    let upstream = FakeUpstream::start().await;
    let prepared = prepare(&upstream, "").await;
    let mut served = Served::start(&mut prepared.command());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = served.log_so_far();

    let answer = readyz(&served.address).await;

    assert_eq!(answer, (200, "ready".to_string()));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = served.log_so_far();
    assert_eq!(after, before, "a request for /readyz was logged");
    served.stop();
}
