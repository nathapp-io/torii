//! Two gateways on one PostgreSQL database: a conversation keeps the account
//! that answered it wherever the next request arrives, and the table that
//! holds it costs no reply when it is slow or gone. Each test does nothing
//! unless `TORII_TEST_DATABASE_URL` is set.

mod common;

use std::process::Child;
use std::time::{Duration, Instant};

use axum::http::HeaderValue;
use common::{ANY_PORT, Canned, FakeUpstream, Served, TestDb, TestGateway, torii, torii_serve};
use torii::secret::MasterKey;

/// Longer than the first rest after a quota reply.
const RESTED: Duration = Duration::from_secs(301);
/// As long as a write may take in these tests.
const SETTLE: Duration = Duration::from_secs(10);

fn toml(address: impl std::fmt::Display) -> String {
    format!("[providers.prov]\nbase_url = \"http://{address}/v1\"\n")
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn reply(status: u16) -> Canned {
    Canned::new(status, &[], vec![])
}

/// A gateway on the database under test, with the accounts `one` and `two` and
/// a key. `None` on SQLite, which keeps its bindings in memory.
async fn gateway(address: impl std::fmt::Display) -> Option<(TestGateway, String)> {
    let gateway = TestGateway::start(&toml(address)).await;
    if !gateway.db.is_postgres() {
        return None;
    }
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    Some((gateway, key))
}

/// One request to `gateway`, with the conversation `session` when it names one.
async fn send(gateway: &TestGateway, key: &str, session: Option<&str>) -> u16 {
    let mut request = client()
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", key)
        .body("{}");
    if let Some(id) = session {
        request = request.header("x-session-id", HeaderValue::from_str(id).unwrap());
    }
    request.send().await.unwrap().status().as_u16()
}

/// The account secrets the upstream was sent, in order.
fn secrets(upstream: &FakeUpstream) -> Vec<String> {
    let seen = upstream.seen();
    seen.iter()
        .map(|seen| seen.values("x-api-key").join(","))
        .collect()
}

/// The words of the `status` row of the account named `name`.
fn status_row(table: &str, name: &str) -> Vec<String> {
    let cells = |line: &str| -> Vec<String> { line.split_whitespace().map(Into::into).collect() };
    table
        .lines()
        .map(cells)
        .find(|cells| cells.iter().any(|cell| cell == name))
        .unwrap_or_else(|| panic!("no row for {name} in:\n{table}"))
}

fn signal(child: &Child, name: &str) {
    let id = child.id().to_string();
    let sent = std::process::Command::new("kill")
        .args([name, &id])
        .status()
        .unwrap();
    assert!(sent.success());
}

/// Waits for `child` to end, or returns at the deadline.
async fn wait_exit(child: &mut Child, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_conversation_moved_on_one_gateway_is_answered_by_that_account_on_the_other() {
    let upstream = FakeUpstream::start().await;
    let Some((a, key)) = gateway(upstream.addr).await else {
        return;
    };
    let b = a.second(&toml(upstream.addr)).await;

    // The first account refuses, so A moves the conversation to the second.
    upstream.enqueue(reply(429));
    assert_eq!(send(&a, &key, Some("S")).await, 200);
    assert_eq!(secrets(&upstream).last().unwrap(), "sk-two");
    assert!(a.pool.settled(SETTLE).await);

    assert_eq!(send(&b, &key, Some("S")).await, 200);

    assert_eq!(secrets(&upstream).last().unwrap(), "sk-two");
}

#[tokio::test]
async fn a_conversation_keeps_its_account_across_a_restart() {
    let upstream = FakeUpstream::start().await;
    let Some((a, key)) = gateway(upstream.addr).await else {
        return;
    };
    upstream.enqueue(reply(429));
    assert_eq!(send(&a, &key, Some("S")).await, 200);
    assert_eq!(secrets(&upstream).last().unwrap(), "sk-two");

    // The rest of the first account is in memory only, and is gone.
    a.clock.advance(RESTED);
    let restarted = a.restart().await;
    assert_eq!(send(&restarted, &key, Some("S")).await, 200);

    assert_eq!(secrets(&upstream).last().unwrap(), "sk-two");
}

#[tokio::test]
async fn the_account_that_rests_on_one_gateway_is_skipped_there_and_followed_by_the_other() {
    let upstream = FakeUpstream::start().await;
    let Some((a, key)) = gateway(upstream.addr).await else {
        return;
    };
    let b = a.second(&toml(upstream.addr)).await;
    upstream.enqueue(reply(429));
    assert_eq!(send(&a, &key, Some("S")).await, 200);
    assert!(a.pool.settled(SETTLE).await);
    // The first account rests on A alone, and is free again before A asks
    // again.
    a.clock.advance(RESTED);
    let bound = secrets(&upstream).len();

    // The bound account refuses on B, which rests it and answers from the
    // other one.
    upstream.enqueue(reply(429));
    assert_eq!(send(&b, &key, Some("S")).await, 200);
    assert_eq!(secrets(&upstream)[bound..], ["sk-two", "sk-one"]);
    assert!(b.pool.settled(SETTLE).await);

    // A does not rest the second account, and follows B all the same.
    assert_eq!(send(&a, &key, Some("S")).await, 200);
    assert_eq!(secrets(&upstream).last().unwrap(), "sk-one");
}

#[tokio::test]
async fn a_lock_that_holds_the_bindings_back_costs_the_caller_no_time() {
    let upstream = FakeUpstream::start().await;
    let Some((a, key)) = gateway(upstream.addr).await else {
        return;
    };
    let held = a.db.hold_writes("sessions").await;

    let started = Instant::now();
    assert_eq!(send(&a, &key, Some("S")).await, 200);
    let took = started.elapsed();
    held.release().await;

    assert!(took < Duration::from_secs(2), "the reply took {took:?}");
    assert!(a.pool.settled(SETTLE).await);
}

#[tokio::test]
async fn a_request_goes_on_when_the_table_of_bindings_cannot_be_read() {
    let upstream = FakeUpstream::start().await;
    let Some((a, key)) = gateway(upstream.addr).await else {
        return;
    };
    a.db.execute("", "ALTER TABLE sessions RENAME TO sessions_away")
        .await;

    // The provider's own status reaches the caller, and the binding that
    // cannot be written costs it nothing either.
    upstream.enqueue(reply(400));
    assert_eq!(send(&a, &key, Some("S")).await, 400);
    assert_eq!(send(&a, &key, Some("S")).await, 200);
}

#[tokio::test]
async fn status_fails_when_the_table_of_bindings_cannot_be_read() {
    let upstream = FakeUpstream::start().await;
    let Some((a, _key)) = gateway(upstream.addr).await else {
        return;
    };
    a.db.execute("", "ALTER TABLE sessions RENAME TO sessions_away")
        .await;

    let home = a.home.path().to_path_buf();
    let ran = tokio::task::spawn_blocking(move || torii(&home).arg("status").output())
        .await
        .unwrap()
        .unwrap();

    let errors = String::from_utf8_lossy(&ran.stderr).into_owned();
    assert_eq!(ran.status.code(), Some(1));
    // As for any other table that cannot be read, and naming neither the table
    // nor the conversation.
    assert!(errors.contains("the gateway store failed"), "{errors}");
    assert!(!errors.contains("sessions"), "{errors}");
}

#[tokio::test]
async fn status_on_one_gateway_counts_the_conversations_of_the_other() {
    let upstream = FakeUpstream::start().await;
    let Some((a, key)) = gateway(upstream.addr).await else {
        return;
    };
    let b = a.second(&toml(upstream.addr)).await;
    assert_eq!(send(&b, &key, Some("S")).await, 200);
    assert!(b.pool.settled(SETTLE).await);

    let home = a.home.path().to_path_buf();
    // Off the runtime's thread, so that the gateway in this process answers.
    let ran = tokio::task::spawn_blocking(move || torii(&home).arg("status").output())
        .await
        .unwrap()
        .unwrap();

    let out = String::from_utf8_lossy(&ran.stdout).into_owned();
    let errors = String::from_utf8_lossy(&ran.stderr).into_owned();
    assert_eq!(ran.status.code(), Some(0), "{errors}");
    // The SESSIONS column of the account that answered.
    assert_eq!(status_row(&out, "one")[8], "1");
    assert_eq!(status_row(&out, "two")[8], "0");
}

#[tokio::test]
async fn the_last_binding_before_a_stop_is_stored_even_when_a_lock_holds_it() {
    let upstream = FakeUpstream::start().await;
    let home = tempfile::TempDir::new().unwrap();
    let config = format!("{ANY_PORT}\n{}", toml(upstream.addr));
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let master = MasterKey::load_or_create(&home.path().join("master.key")).unwrap();
    let db = TestDb::new(home.path()).await;
    if !db.is_postgres() {
        return;
    }
    let store = db.store().await;
    let one = db.add_account("prov", "one", &master.seal(b"sk-one")).await;
    let key = store.create_key("caller", None).await.unwrap().1;
    let mut command = torii_serve(home.path());
    command.envs(db.envs());
    let mut served = Served::start(&mut command);

    // The reply comes back while its binding waits for the lock, which is let
    // go half a second after the signal.
    let held = db.hold_writes("sessions").await;
    let body = "{}";
    let posted = client()
        .post(format!("http://{}/p/prov/v1/messages", served.address))
        .header("x-api-key", &key)
        .header("x-session-id", "S")
        .body(body)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(posted, 200);
    db.until_waiting("sessions", 1).await;

    signal(&served.child, "-TERM");
    tokio::time::sleep(Duration::from_millis(500)).await;
    held.release().await;
    let ended = wait_exit(&mut served.child, Duration::from_secs(20)).await;
    let log = served.stop();
    assert!(ended, "torii did not stop:\n{log}");

    let rows = db.rows("SELECT account_id FROM sessions").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][0].int(), Some(one));
}
