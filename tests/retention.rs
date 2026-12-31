//! `[ledger] keep_days`: old usage goes, and nothing that still counts.

mod common;

use std::fs;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{ANY_PORT, FakeUpstream, Served, TestDb, TestGateway, give_key, torii, torii_serve};
use tempfile::TempDir;
use torii::clock::Clock;
use torii::limits::parse_rule;
use torii::retention::prune;
use torii::store::{GroupBy, Store};

const DAY: Duration = Duration::from_secs(86_400);
const LIMIT: Duration = Duration::from_secs(60);

async fn count(db: &TestDb) -> i64 {
    let rows = db.rows("SELECT COUNT(*) FROM ledger").await;
    rows[0][0].int().unwrap()
}

/// `count` rows of key 1, one a minute, the first at `from`.
async fn add(db: &TestDb, from: SystemTime, count: i64) {
    let from = from.duration_since(UNIX_EPOCH).unwrap().as_millis();
    let sqlite = format!(
        "WITH RECURSIVE n(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM n WHERE n + 1 < {count})
         INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed, uid)
         SELECT {from} + n * 60000, 1, 'prov', 'opaque', 200, 1, 1, '{from}-' || n FROM n"
    );
    let postgres = format!(
        "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed, uid)
         SELECT {from} + n * 60000, 1, 'prov', 'opaque', 200, 1, true, '{from}-' || n
         FROM generate_series(0::bigint, {count} - 1) n"
    );
    db.execute(&sqlite, &postgres).await;
}

#[tokio::test]
async fn all_that_is_too_old_goes_however_much_it_is() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let now = UNIX_EPOCH + 20_000 * DAY;
    add(&db, now - 50 * DAY, 2_500).await;
    add(&db, now - 34 * DAY, 10).await;

    let pruned = prune(&store, 35 * DAY, now, || true).await;

    assert_eq!(pruned.rows, 2_500);
    assert!(pruned.error.is_none());
    assert_eq!(count(&db).await, 10);
}

/// As when a reload takes a wrong number back.
#[tokio::test]
async fn it_ends_when_it_is_no_longer_wanted() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let now = UNIX_EPOCH + 20_000 * DAY;
    add(&db, now - 50 * DAY, 3_500).await;
    let asked = std::cell::Cell::new(0);
    let wanted = || {
        asked.set(asked.get() + 1);
        asked.get() < 2
    };

    let pruned = prune(&store, 35 * DAY, now, wanted).await;

    assert_eq!(pruned.rows, 2_000);
    assert_eq!(count(&db).await, 1_500);
}

#[tokio::test]
async fn a_reload_ends_a_run_that_is_under_way() {
    let (home, db) = home("[ledger]\nkeep_days = 35").await;
    // For more than ten seconds, at a thousand rows in a tenth of one.
    add(&db, SystemTime::now() - 400 * DAY, 200_000).await;
    let _served = Served::start(torii_serve(home.path()).envs(db.envs()));

    config(&home, "");
    let reload = torii(home.path()).arg("reload").output().unwrap();
    assert!(reload.status.success());

    // The batch that was under way may still end.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let left = count(&db).await;
    assert!(left > 6, "it was over before the reload");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(count(&db).await, left);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_does_not_hide_what_was_deleted_before_it() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let now = UNIX_EPOCH + 20_000 * DAY;
    add(&db, now - 50 * DAY, 2_500).await;
    let wanted = || {
        // Between two batches, on a thread that may wait.
        let drop = async { db.execute("DROP TABLE ledger", "DROP TABLE ledger").await };
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(drop));
        true
    };

    let pruned = prune(&store, 35 * DAY, now, wanted).await;

    assert_eq!(pruned.rows, 1_000);
    assert!(pruned.error.is_some());
}

/// On the last day of the longest month, with the shortest time there is.
#[tokio::test]
async fn a_monthly_limit_and_a_stop_hold_after_it() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    ))
    .await;
    gateway.account("prov", "one", "sk-one").await;
    let limited = gateway.key("limited").await;
    let strict = gateway.key("strict").await;
    let store: &Store = &gateway.store;
    let set = |text: &str| [parse_rule(text).unwrap()];
    store
        .set_key_limits(1, &set("month:requests=2"))
        .await
        .unwrap();
    store
        .set_key_limits(2, &set("month:tokens=1000000"))
        .await
        .unwrap();
    store.set_key_uncounted(2, Some(UNIX_EPOCH)).await.unwrap();
    // The first second of 2027-03-01, and later the last ones of that month.
    let first = UNIX_EPOCH + Duration::from_secs(1_803_859_200);
    let ahead = first.duration_since(gateway.clock.now()).unwrap();
    gateway.clock.advance(ahead);
    let post = async |key: &str| {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = client.post(gateway.url("/p/prov/v1/messages")).body("{}");
        let reply = request.header("x-api-key", key).send().await.unwrap();
        reply.status().as_u16()
    };
    // The fake upstream reports no use, so the second key is stopped by it.
    assert_eq!((post(&limited).await, post(&strict).await), (200, 200));
    gateway.clock.advance(Duration::from_secs(1));
    assert_eq!(post(&limited).await, 200);
    assert!(store.flush(LIMIT).await);
    gateway.clock.advance(31 * DAY - Duration::from_secs(10));

    let now = gateway.clock.now();
    add(&gateway.db, now - 36 * DAY, 3).await;

    let pruned = prune(store, 35 * DAY, now, || true).await;

    assert_eq!(pruned.rows, 3);

    assert_eq!((post(&limited).await, post(&strict).await), (429, 429));
}

/// A home whose config keeps usage as `ledger` says, with 5 rows from 40 days
/// ago and one from now.
async fn home(ledger: &str) -> (TempDir, TestDb) {
    let home = TempDir::new().unwrap();
    config(&home, ledger);
    give_key(home.path());
    let db = TestDb::new(home.path()).await;
    drop(db.store().await);
    add(&db, SystemTime::now() - 40 * DAY, 5).await;
    add(&db, SystemTime::now(), 1).await;
    (home, db)
}

fn config(home: &TempDir, ledger: &str) {
    let text = format!("{ANY_PORT}\n{ledger}\n");
    fs::write(home.path().join("config.toml"), text).unwrap();
}

async fn until_left(db: &TestDb, rows: i64) {
    let end = Instant::now() + LIMIT;
    while count(db).await != rows {
        assert!(Instant::now() < end, "{} rows are left", count(db).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_gateway_lets_old_usage_go_by_itself_and_says_how_much() {
    let (home, db) = home("[ledger]\nkeep_days = 35").await;
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));

    until_left(&db, 1).await;

    // The line comes after the last row is gone.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let log = served.stop();
    assert!(log.contains("old usage was deleted rows=5"), "{log}");
}

#[tokio::test]
async fn it_keeps_all_until_a_reload_says_otherwise() {
    let (home, db) = home("").await;
    let _served = Served::start(torii_serve(home.path()).envs(db.envs()));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(count(&db).await, 6);

    config(&home, "[ledger]\nkeep_days = 35");
    let reload = torii(home.path()).arg("reload").output().unwrap();

    let said = String::from_utf8_lossy(&reload.stdout).into_owned();
    assert!(reload.status.success() && said.contains("ledger"), "{said}");
    until_left(&db, 1).await;
}

/// A report of the time that is kept has all of it.
#[tokio::test]
async fn a_report_of_what_is_kept_is_whole() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let now = UNIX_EPOCH + 20_000 * DAY;
    add(&db, now - 36 * DAY, 3).await;
    add(&db, now - 30 * DAY, 4).await;
    let before = store.report(GroupBy::Key, now - 35 * DAY).await.unwrap();

    assert_eq!(prune(&store, 35 * DAY, now, || true).await.rows, 3);

    let after = store.report(GroupBy::Key, now - 35 * DAY).await.unwrap();
    assert_eq!(after, before);
    assert_eq!(after[0].totals.requests, 4);
}
