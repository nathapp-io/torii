//! What callers and the operator are told while the database cannot be reached
//! or used. All but the SQLite test need a server, and do nothing without
//! `TORII_TEST_DATABASE_URL`.

mod common;

use std::path::Path;
use std::process::Output;
use std::time::Duration;

use common::{Canned, Cell, FakeUpstream, Link, TestGateway};
use serde_json::Value;
use tokio::time::{Instant, sleep, timeout};

/// The longest a request may wait to be refused.
const REFUSED_WITHIN: Duration = Duration::from_secs(6);
/// The longest the gateway may take to serve again once the database is back.
const BACK_WITHIN: Duration = Duration::from_secs(10);
const MESSAGE: &str = "the gateway's database cannot be reached";

fn providers(upstream: &FakeUpstream) -> String {
    format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    )
}

/// A gateway with one account, its database behind a link, and a key.
async fn linked() -> Option<(FakeUpstream, TestGateway, Link, String)> {
    let upstream = FakeUpstream::start().await;
    let (gateway, link) = TestGateway::start_through_link(&providers(&upstream)).await?;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    Some((upstream, gateway, link, key))
}

async fn send(gateway: &TestGateway, key: &str) -> reqwest::Response {
    send_to(gateway, key, "/p/prov/v1/messages").await
}

async fn send_to(gateway: &TestGateway, key: &str, path: &str) -> reqwest::Response {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    client
        .post(gateway.url(path))
        .header("x-api-key", key)
        .body("{}")
        .send()
        .await
        .unwrap()
}

/// That `response` is the gateway's own refusal for an unreachable database.
async fn assert_unavailable(response: reqwest::Response) {
    assert_eq!(response.status().as_u16(), 503);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body["error"]["type"], "gateway_store_unavailable");
    assert_eq!(body["error"]["message"], MESSAGE);
}

async fn assert_refused_in_time(gateway: &TestGateway, key: &str) {
    let response = timeout(REFUSED_WITHIN, send(gateway, key)).await;
    assert_unavailable(response.expect("no answer in time")).await;
}

async fn assert_serves_again(gateway: &TestGateway, key: &str) {
    let deadline = Instant::now() + BACK_WITHIN;
    loop {
        let response = send(gateway, key).await;
        let status = response.status().as_u16();
        response.bytes().await.unwrap();
        if status == 200 {
            return;
        }
        assert_eq!(status, 503);
        assert!(Instant::now() < deadline, "still refused");
        sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn an_outage_refuses_new_requests_and_loses_no_usage() {
    let Some((upstream, gateway, link, key)) = linked().await else {
        return;
    };
    let first = send(&gateway, &key).await;
    assert_eq!(first.status().as_u16(), 200);
    first.bytes().await.unwrap();
    let parts = vec![b"one".to_vec(), b"two".to_vec()];
    upstream.enqueue(Canned::new(200, &[], parts).delayed(Duration::from_secs(1)));
    let mut streaming = send(&gateway, &key).await;
    assert_eq!(streaming.chunk().await.unwrap().unwrap(), "one");

    link.cut();

    assert_eq!(streaming.chunk().await.unwrap().unwrap(), "two");
    assert_eq!(streaming.chunk().await.unwrap(), None);
    // The second goes over a new connection, the first maybe over a dead one.
    assert_refused_in_time(&gateway, &key).await;
    assert_refused_in_time(&gateway, &key).await;
    assert_eq!(upstream.seen().len(), 2);

    link.restore();

    assert_serves_again(&gateway, &key).await;
    assert!(gateway.store.flush(BACK_WITHIN).await);
    let stored = gateway
        .db
        .rows("SELECT COUNT(*), COUNT(DISTINCT uid) FROM ledger")
        .await;
    assert_eq!(stored, [vec![Cell::Int(3), Cell::Int(3)]]);
}

#[tokio::test]
async fn a_database_that_stops_answering_refuses_new_requests() {
    let Some((upstream, gateway, link, key)) = linked().await else {
        return;
    };
    assert_eq!(send(&gateway, &key).await.status().as_u16(), 200);

    link.freeze();

    // The first waits on a connection that is open, a later one for a new one.
    assert_refused_in_time(&gateway, &key).await;
    assert_refused_in_time(&gateway, &key).await;
    assert_eq!(upstream.seen().len(), 1);

    link.restore();
    assert_serves_again(&gateway, &key).await;
}

#[tokio::test]
async fn a_disabled_key_is_not_let_in_during_an_outage() {
    let Some((upstream, gateway, link, key)) = linked().await else {
        return;
    };
    assert_eq!(send(&gateway, &key).await.status().as_u16(), 200);
    let found = gateway.store.find_key(&key).await.unwrap().unwrap();
    assert!(
        gateway
            .store
            .set_key_enabled(found.key.id, false)
            .await
            .unwrap()
    );

    link.cut();

    assert_refused_in_time(&gateway, &key).await;
    assert_refused_in_time(&gateway, &key).await;
    assert_eq!(upstream.seen().len(), 1);
}

#[tokio::test]
async fn an_outage_after_the_key_check_is_refused_the_same_way() {
    let Some((upstream, gateway, link, key)) = linked().await else {
        return;
    };
    let lock = gateway.db.hold_accounts().await;
    let cut_once_waiting = async {
        let waiting = "SELECT COUNT(*) FROM pg_locks \
                       WHERE NOT granted AND relation = 'accounts'::regclass";
        while gateway.db.rows(waiting).await[0][0] == Cell::Int(0) {
            sleep(Duration::from_millis(10)).await;
        }
        link.cut();
    };

    let answered = async { tokio::join!(send(&gateway, &key), cut_once_waiting) };
    let (response, ()) = timeout(REFUSED_WITHIN, answered).await.unwrap();

    assert_unavailable(response).await;
    assert_eq!(upstream.seen().len(), 0);
    lock.release().await;
    // No account was tried, so it does not use up a requests limit.
    link.restore();
    assert!(gateway.store.flush(BACK_WITHIN).await);
    let stored = gateway.db.rows("SELECT COUNT(*) FROM ledger").await;
    assert_eq!(stored[0][0], Cell::Int(0));
}

/// Cuts the link while the provider has the first request and has yet to reply.
async fn cut_when_the_provider_is_asked(upstream: &FakeUpstream, link: &Link) {
    while upstream.seen().is_empty() {
        sleep(Duration::from_millis(10)).await;
    }
    link.cut();
}

async fn statuses(gateway: &TestGateway) -> Vec<Vec<Cell>> {
    assert!(gateway.store.flush(BACK_WITHIN).await);
    gateway.db.rows("SELECT status FROM ledger").await
}

#[tokio::test]
async fn a_reply_in_hand_is_passed_on_when_the_next_account_cannot_be_read() {
    let Some((upstream, gateway, link, key)) = linked().await else {
        return;
    };
    gateway.account("prov", "two", "sk-two").await;
    let limited = Canned::new(429, &[("retry-after", "17")], vec![b"slow down".to_vec()]);
    upstream.enqueue_stalled(limited, Duration::from_millis(500));

    let cut = cut_when_the_provider_is_asked(&upstream, &link);
    let (response, ()) = tokio::join!(send(&gateway, &key), cut);

    assert_eq!(response.status().as_u16(), 429);
    assert_eq!(response.headers()["retry-after"], "17");
    assert_eq!(response.text().await.unwrap(), "slow down");
    assert_eq!(upstream.seen().len(), 1);
    link.restore();
    assert_eq!(statuses(&gateway).await, [vec![Cell::Int(429)]]);
}

#[tokio::test]
async fn with_no_reply_in_hand_the_next_account_that_cannot_be_read_gives_503() {
    let upstream = FakeUpstream::start().await;
    let toml = format!("{}idle_timeout_secs = 1\n", providers(&upstream));
    let Some((gateway, link)) = TestGateway::start_through_link(&toml).await else {
        return;
    };
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    let late = Canned::new(200, &[], vec![]);
    upstream.enqueue_stalled(late, Duration::from_secs(5));

    let cut = cut_when_the_provider_is_asked(&upstream, &link);
    // Nobody is billed for it, so it goes on after a silence.
    let counting = send_to(&gateway, &key, "/p/prov/v1/messages/count_tokens");
    let (response, ()) = tokio::join!(counting, cut);

    assert_unavailable(response).await;
    assert_eq!(upstream.seen().len(), 1);
    // An account was tried, so the request counts.
    link.restore();
    assert_eq!(statuses(&gateway).await, [vec![Cell::Int(503)]]);
}

/// A server that answers and refuses to write: a full disk, a failed write, a
/// standby that took over.
#[tokio::test]
async fn a_server_that_refuses_writes_says_the_same_and_keeps_the_usage() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&providers(&upstream)).await;
    if !gateway.db.is_postgres() {
        return;
    }
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;

    for (stored, code) in (1..).zip(["53100", "58030", "25006"]) {
        let refuse = format!(
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql
             AS $$ BEGIN RAISE SQLSTATE '{code}'; END $$;
             CREATE TRIGGER refuse BEFORE INSERT ON ledger
             FOR EACH ROW EXECUTE FUNCTION refuse();
             CREATE TRIGGER refuse BEFORE INSERT ON gateway_keys
             FOR EACH ROW EXECUTE FUNCTION refuse();"
        );
        gateway.db.execute("", &refuse).await;

        assert_eq!(send(&gateway, &key).await.status().as_u16(), 200);
        let kept = !gateway.store.flush(Duration::from_millis(300)).await;
        let refused = torii(gateway.home.path(), &["key", "create", "refused"]).await;
        let allow = "DROP FUNCTION refuse CASCADE";
        gateway.db.execute("", allow).await;

        assert!(kept, "{code}");
        assert_says_unavailable(refused);
        assert!(gateway.store.flush(BACK_WITHIN).await, "{code}");
        let rows = gateway.db.rows("SELECT COUNT(*) FROM ledger").await;
        assert_eq!(rows[0][0], Cell::Int(stored), "{code}");
    }
}

/// The built `torii` against the gateway of `home`.
async fn torii(home: &Path, args: &'static [&str]) -> Output {
    let home = home.to_path_buf();
    let run = move || {
        assert_cmd::Command::new(env!("CARGO_BIN_EXE_torii"))
            .args(args)
            .env("TORII_HOME", home)
            .timeout(Duration::from_secs(30))
            .output()
            .unwrap()
    };
    tokio::task::spawn_blocking(run).await.unwrap()
}

fn assert_says_unavailable(output: Output) {
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr, format!("torii: {MESSAGE}\n"));
}

#[tokio::test]
async fn admin_commands_say_the_database_cannot_be_reached() {
    let Some((_upstream, gateway, link, _key)) = linked().await else {
        return;
    };

    link.cut();

    for args in [
        &["key", "list"][..],
        &["key", "disable", "1"],
        &["account", "list"],
        &["status"],
        &["usage"],
    ] {
        assert_says_unavailable(torii(gateway.home.path(), args).await);
    }
}

/// On SQLite whatever the other tests use: another process holds the write
/// lock for longer than a write waits for it.
#[tokio::test]
async fn a_locked_sqlite_database_refuses_a_command_with_the_same_message() {
    let gateway = TestGateway::start_on_sqlite("").await;
    let lock = gateway.db.hold_ledger().await;

    let refused = torii(gateway.home.path(), &["key", "create", "locked-out"]).await;
    lock.release().await;

    assert_says_unavailable(refused);
}
