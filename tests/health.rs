//! Counting what came of each attempt, also of those that the caller never
//! sees because another account served the request.

mod common;

use std::time::{Duration, UNIX_EPOCH};

use common::{ANY_PORT, Canned, FakeUpstream, Served, TestDb, TestGateway, give_key, torii_serve};
use torii::attempts::{Attempts, Came};
use torii::clock::Clock;
use torii::store::Store;

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

async fn setup(more: &str) -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let address = upstream.addr;
    let toml = format!("[providers.prov]\nbase_url = \"http://{address}\"\n{more}");
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

fn request(gateway: &TestGateway, key: &str) -> reqwest::RequestBuilder {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.post(gateway.url("/p/prov/v1/messages"));
    request.header("x-api-key", key).body("{}")
}

async fn post(gateway: &TestGateway, key: &str) -> u16 {
    request(gateway, key)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Per account what came and how often, over all hours and times.
async fn counted(attempts: &Attempts, store: &Store) -> Vec<(i64, Came, u64)> {
    let mut sums = std::collections::BTreeMap::new();
    for row in attempts.since(store, UNIX_EPOCH).await.unwrap() {
        *sums.entry((row.account_id, row.came)).or_default() += row.count;
    }
    sums.into_iter()
        .map(|((id, came), n)| (id, came, n))
        .collect()
}

async fn of(gateway: &TestGateway) -> Vec<(i64, Came, u64)> {
    counted(&gateway.state.attempts, &gateway.store).await
}

fn reply(status: u16) -> Canned {
    Canned::new(status, &[], vec![b"{}".to_vec()])
}

#[tokio::test]
async fn a_failure_that_another_account_makes_up_for_is_counted() {
    for (status, came, tries) in [
        (429, Came::Quota, 1),
        (401, Came::Refused, 1),
        (503, Came::Error, 3),
    ] {
        let (upstream, gateway, key) = setup("").await;
        for _ in 0..tries {
            upstream.enqueue(reply(status));
        }

        assert_eq!(post(&gateway, &key).await, 200);

        assert_eq!(of(&gateway).await, [(1, came, tries), (2, Came::Ok, 1)]);
    }
}

/// Such a reply says more about the request than about the account.
#[tokio::test]
async fn a_request_that_the_provider_rejects_is_counted_apart() {
    let (upstream, gateway, key) = setup("").await;
    upstream.enqueue(reply(400));

    assert_eq!(post(&gateway, &key).await, 400);

    assert_eq!(of(&gateway).await, [(1, Came::Rejected, 1)]);
}

#[tokio::test]
async fn a_provider_that_is_not_there_gives_no_reply() {
    // No test is ever given a port this low.
    let toml = "[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n";
    let gateway = TestGateway::start(toml).await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;

    assert_eq!(post(&gateway, &key).await, 502);

    let none = Came::NoReply;
    assert_eq!(of(&gateway).await, [(1, none, 3), (2, none, 1)]);
}

/// A body that is streamed is not known to be whole, but a provider that is not
/// there, or is silent once it has all of it, is not the caller's doing.
#[tokio::test]
async fn a_streamed_upload_does_not_hide_a_provider_that_fails() {
    const LARGE: usize = 33 * 1024 * 1024;
    let upstream = FakeUpstream::start().await;
    upstream.enqueue_stalled(reply(200), Duration::from_secs(600));
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n\
         [providers.mute]\nbase_url = \"http://{}\"\nidle_timeout_secs = 5\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("mute", "two", "sk-two").await;
    let key = gateway.key("caller").await;

    for provider in ["prov", "mute"] {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = client.post(gateway.url(&format!("/p/{provider}/v1/messages")));
        let request = request.header("x-api-key", &key).body(vec![b' '; LARGE]);
        // The answer may be lost when the upload is still under way.
        if let Ok(answer) = request.send().await {
            assert_eq!(answer.status(), 502, "{provider}");
        }
    }

    let none = Came::NoReply;
    assert_eq!(of(&gateway).await, [(1, none, 1), (2, none, 1)]);
}

#[tokio::test]
async fn a_caller_that_leaves_before_the_reply_blames_nobody() {
    let (upstream, gateway, key) = setup("").await;
    upstream.enqueue_stalled(reply(200), Duration::from_secs(60));

    let waiting = tokio::spawn(request(&gateway, &key).send());
    let arrived = async {
        while upstream.seen().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let arrived = tokio::time::timeout(Duration::from_secs(30), arrived).await;
    arrived.expect("the provider got no request");
    waiting.abort();

    let seen = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let counted = of(&gateway).await;
            if !counted.is_empty() {
                return counted;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    assert_eq!(seen.await.unwrap(), [(1, Came::Unanswered, 1)]);
}

/// A refused request reaches no account.
#[tokio::test]
async fn what_torii_refuses_is_no_attempt() {
    let (_upstream, gateway, _) = setup("").await;

    assert_eq!(post(&gateway, "torii_wrong").await, 401);

    assert_eq!(of(&gateway).await, []);
}

/// The time to the start of the reply, and not to its end.
#[tokio::test]
async fn only_a_good_reply_has_a_time_and_a_long_one_is_not_slow() {
    let (upstream, gateway, key) = setup("").await;
    let chunks = vec![b"a".to_vec(), b"b".to_vec()];
    upstream.enqueue(reply(503));
    upstream.enqueue(Canned::new(200, &[], chunks).delayed(Duration::from_secs(3)));

    let answer = request(&gateway, &key).send().await.unwrap();
    assert_eq!(answer.bytes().await.unwrap().len(), 2);

    let rows = gateway.state.attempts.since(&gateway.store, UNIX_EPOCH);
    let rows = rows.await.unwrap();
    let time = |came| rows.iter().find(|row| row.came == came).unwrap().took;
    assert_eq!(time(Came::Error), None);
    assert!(time(Came::Ok).unwrap() < Duration::from_secs(3));
}

#[tokio::test]
async fn counts_from_memory_and_the_database_add_up_once() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let now = UNIX_EPOCH + 1000 * DAY;
    let attempts = Attempts::default();
    let took = Duration::from_millis(700);
    attempts.note(now, 1, Came::Ok, Some(took));
    attempts.note(now + HOUR, 1, Came::Ok, Some(took));
    attempts.store(&store, now).await.unwrap();
    attempts.store(&store, now).await.unwrap();
    attempts.note(now, 1, Came::Ok, Some(took));
    attempts.note(now, 2, Came::Quota, None);

    let found = counted(&attempts, &store).await;

    assert_eq!(found, [(1, Came::Ok, 3), (2, Came::Quota, 1)]);
    // Another instance sees what is stored.
    let other = counted(&Attempts::default(), &store).await;
    assert_eq!(other, [(1, Came::Ok, 2)]);
    let later = attempts.since(&store, now + HOUR).await.unwrap();
    assert_eq!(later.iter().map(|row| row.count).sum::<u64>(), 1);
}

#[tokio::test]
async fn counts_older_than_90_days_are_let_go_of() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let now = UNIX_EPOCH + 1000 * DAY;
    let attempts = Attempts::default();
    attempts.note(now - 91 * DAY, 1, Came::Ok, None);
    attempts.note(now - 89 * DAY, 1, Came::Ok, None);

    attempts.store(&store, now).await.unwrap();

    assert_eq!(counted(&attempts, &store).await, [(1, Came::Ok, 1)]);
}

#[tokio::test]
async fn a_stop_stores_the_last_counts() {
    let upstream = FakeUpstream::start().await;
    let home = tempfile::TempDir::new().unwrap();
    let config = format!(
        "{ANY_PORT}\n[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let db = TestDb::new(home.path()).await;
    give_key(home.path());
    let master = torii::secret::MasterKey::load(&home.path().join("master.key")).unwrap();
    let (_, key) = db.store().await.create_key("caller", None).await.unwrap();
    db.add_account("prov", "one", &master.seal(b"sk-one")).await;
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/p/prov/v1/messages", served.address);
    let sent = client.post(url).header("x-api-key", key).body("{}").send();
    assert_eq!(sent.await.unwrap().status(), 200);

    let pid = served.child.id().to_string();
    let kill = std::process::Command::new("kill").arg(pid).status();
    assert!(kill.unwrap().success());
    served.child.wait().unwrap();

    let stored = counted(&Attempts::default(), &db.store().await).await;
    assert_eq!(stored, [(1, Came::Ok, 1)]);
}

#[tokio::test]
async fn a_database_that_is_gone_costs_no_reply() {
    let (_upstream, gateway, key) = setup("").await;
    let sql = "DROP TABLE attempts";
    gateway.db.execute(sql, sql).await;

    assert_eq!(post(&gateway, &key).await, 200);

    let attempts = &gateway.state.attempts;
    let now = gateway.clock.now();
    assert!(attempts.store(&gateway.store, now).await.is_err());
    assert_eq!(post(&gateway, &key).await, 200);
}

/// SQLite has one connection, for which every request would wait too.
#[tokio::test]
async fn counts_do_not_wait_for_the_lock_of_another_program() {
    let (_upstream, gateway, key) = setup("").await;
    if gateway.db.is_postgres() {
        return;
    }
    let now = gateway.clock.now();
    gateway.state.attempts.note(now, 1, Came::Ok, None);
    let reason = torii::refusals::Reason::Limit;
    gateway.state.refusals.note(now, Some(1), reason);
    let held = gateway.db.hold_ledger().await;
    // Far less than the 5 seconds that a statement may wait, and far more than
    // one that does not wait takes.
    let soon = Duration::from_secs(4);

    let (store, state) = (&gateway.store, &gateway.state);
    let stored = async {
        let attempts = state.attempts.store(store, now).await;
        (attempts, state.refusals.store(store, now).await)
    };
    let (attempts, refusals) = tokio::time::timeout(soon, stored).await.expect("it waited");

    assert!(attempts.is_err() && refusals.is_err());
    held.release().await;
    // Nothing was lost by that.
    assert_eq!(post(&gateway, &key).await, 200);
    state.attempts.store(store, now).await.unwrap();
    state.refusals.store(store, now).await.unwrap();
    let stored = counted(&Attempts::default(), store).await;
    assert_eq!(stored, [(1, Came::Ok, 2)]);
}
