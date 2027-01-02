//! Counting the requests that the gateway refuses.

mod common;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{ANY_PORT, FakeUpstream, Served, TestDb, TestGateway, give_key, torii_serve};
use reqwest::Method;
use torii::clock::Clock;
use torii::limits::parse_rule;
use torii::refusals::{Reason, Refusals, Refused};
use torii::store::{KeyChange, Store};

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

async fn setup(more: &str) -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let address = upstream.addr;
    let toml = format!("[providers.prov]\nbase_url = \"http://{address}\"\n{more}");
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

async fn send(gateway: &TestGateway, key: &str, method: Method, path: &str) -> u16 {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.request(method, gateway.url(path)).body("{}");
    let reply = request.header("x-api-key", key).send().await.unwrap();
    reply.status().as_u16()
}

async fn post(gateway: &TestGateway, key: &str) -> u16 {
    send(gateway, key, Method::POST, "/p/prov/v1/messages").await
}

/// Who was refused, why and how often, over all hours.
async fn counted(gateway: &TestGateway) -> Vec<(Option<i64>, Reason, u64)> {
    of(&gateway.state.refusals, &gateway.store).await
}

async fn of(refusals: &Refusals, store: &Store) -> Vec<(Option<i64>, Reason, u64)> {
    let rows = refusals.since(store, UNIX_EPOCH).await.unwrap();
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|row| (row.key_id, row.reason, row.count))
        .collect();
    rows.sort();
    rows
}

#[tokio::test]
async fn each_refusal_is_counted_once_under_its_key_and_reason() {
    let (_upstream, gateway, key) = setup("allow_paths = [\"inference\"]\n").await;
    let store = &gateway.store;
    let off = gateway.key("off").await;
    store.set_key_enabled(2, false).await.unwrap();
    let old = gateway.key("old").await;
    let ended = KeyChange {
        expires: Some(Some(gateway.clock.now())),
        ..KeyChange::default()
    };
    store.edit_key(3, ended).await.unwrap();
    let spent = gateway.key("spent").await;
    let rule = parse_rule("day:requests=1").unwrap();
    store.set_key_limits(4, &[rule]).await.unwrap();
    store.create_project("shut", None, &[]).await.unwrap();
    let shut = gateway.key_in("shut", "shut-in", None).await;
    store.set_project_enabled("shut", false).await.unwrap();

    assert_eq!(post(&gateway, &key).await, 200);
    assert_eq!(post(&gateway, &spent).await, 200);
    assert_eq!(counted(&gateway).await, []);
    for (key, status) in [(&off, 401), (&old, 401), (&spent, 429), (&shut, 401)] {
        assert_eq!(post(&gateway, key).await, status);
    }
    assert_eq!(
        send(&gateway, &key, Method::GET, "/p/prov/v1/files").await,
        403
    );
    assert_eq!(
        send(&gateway, &key, Method::POST, "/p/absent/v1/messages").await,
        404
    );
    assert_eq!(
        send(&gateway, &key, Method::GET, "/p/prov/v1/models?k=torii_x").await,
        400
    );

    let expected = [
        (Some(1), Reason::Forbidden, 1),
        (Some(1), Reason::Invalid, 2),
        (Some(2), Reason::Disabled, 1),
        (Some(3), Reason::Expired, 1),
        (Some(4), Reason::Limit, 1),
        (Some(5), Reason::Disabled, 1),
    ];
    assert_eq!(counted(&gateway).await, expected);
}

#[tokio::test]
async fn a_stop_and_a_cap_have_reasons_of_their_own() {
    let (upstream, gateway, key) = setup("[load]\nparallel_per_key = 1\n").await;
    let hold = upstream.enqueue_held(common::Canned::new(200, &[], vec![]));
    let first = tokio::spawn({
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = gateway.url("/p/prov/v1/audio/speech");
        client.post(url).header("x-api-key", &key).body("{}").send()
    });
    while upstream.seen().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(post(&gateway, &key).await, 429);
    hold.send(()).unwrap();
    first.await.unwrap().unwrap().bytes().await.unwrap();
    let rule = parse_rule("day:tokens=1000").unwrap();
    gateway.store.set_key_limits(1, &[rule]).await.unwrap();
    let since = Some(gateway.clock.now());
    gateway.store.set_key_uncounted(1, since).await.unwrap();

    assert_eq!(post(&gateway, &key).await, 429);

    let expected = [
        (Some(1), Reason::Uncounted, 1),
        (Some(1), Reason::Parallel, 1),
    ];
    assert_eq!(counted(&gateway).await, expected);
}

/// Whoever guesses keys fills no table.
#[tokio::test]
async fn all_unknown_keys_are_one_row() {
    let refusals = Refusals::default();
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let now = UNIX_EPOCH + 1000 * DAY;
    for _ in 0..1000 {
        refusals.note(now, None, Reason::UnknownKey);
    }

    refusals.store(&store, now).await.unwrap();

    assert_eq!(db.rows("SELECT hour FROM refusals").await.len(), 1);
    assert_eq!(
        of(&refusals, &store).await,
        [(None, Reason::UnknownKey, 1000)]
    );
}

#[tokio::test]
async fn missing_and_malformed_keys_are_unknown_ones() {
    let (_upstream, gateway, _) = setup("").await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let bare = client.post(gateway.url("/p/prov/v1/messages")).send().await;
    assert_eq!(bare.unwrap().status().as_u16(), 401);
    assert_eq!(post(&gateway, "sk-other").await, 401);
    assert_eq!(
        post(&gateway, &format!("torii_{}", "a".repeat(43))).await,
        401
    );

    assert_eq!(counted(&gateway).await, [(None, Reason::UnknownKey, 3)]);
}

/// The gateway's own failure is no refusal of the key.
#[tokio::test]
async fn a_failed_database_is_not_counted() {
    let (_upstream, gateway, key) = setup("").await;
    let away = "ALTER TABLE gateway_keys RENAME TO gone";
    gateway.db.execute(away, away).await;
    assert_eq!(post(&gateway, &key).await, 500);

    assert_eq!(counted(&gateway).await, []);
}

#[tokio::test]
async fn counts_wait_while_they_cannot_be_stored_and_are_added_once() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let refusals = Refusals::default();
    let now = UNIX_EPOCH + 1000 * DAY;
    refusals.note(now, Some(1), Reason::Limit);
    let away = "ALTER TABLE refusals RENAME TO gone";
    db.execute(away, away).await;
    assert!(refusals.store(&store, now).await.is_err());
    refusals.note(now, Some(1), Reason::Limit);
    let back = "ALTER TABLE gone RENAME TO refusals";
    db.execute(back, back).await;
    // Seen before they are stored too.
    assert_eq!(of(&refusals, &store).await, [(Some(1), Reason::Limit, 2)]);

    refusals.store(&store, now).await.unwrap();
    refusals.store(&store, now).await.unwrap();

    assert_eq!(of(&refusals, &store).await, [(Some(1), Reason::Limit, 2)]);
    let afresh = Refusals::default();
    assert_eq!(of(&afresh, &store).await, [(Some(1), Reason::Limit, 2)]);
}

#[tokio::test]
async fn the_counts_of_several_instances_add_up() {
    let db = TestDb::temporary().await;
    let now = UNIX_EPOCH + 1000 * DAY;
    let instances = [Refusals::default(), Refusals::default()];
    let store = db.store().await;
    for (count, refusals) in [2, 3].into_iter().zip(&instances) {
        for _ in 0..count {
            refusals.note(now, Some(1), Reason::Expired);
        }
        refusals.store(&store, now).await.unwrap();
    }

    assert_eq!(
        of(&instances[0], &store).await,
        [(Some(1), Reason::Expired, 5)]
    );
}

#[tokio::test]
async fn counts_are_by_the_hour_and_are_kept_for_90_days() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let refusals = Refusals::default();
    let start = UNIX_EPOCH + 1000 * DAY;
    let noted = |at: SystemTime| refusals.note(at, Some(1), Reason::Limit);
    noted(start);
    noted(start + HOUR - Duration::from_millis(1));
    noted(start + HOUR);
    refusals.store(&store, start + HOUR).await.unwrap();

    let since = async |from| refusals.since(&store, from).await.unwrap();
    let row = |hour, count| Refused {
        hour,
        key_id: Some(1),
        reason: Reason::Limit,
        count,
    };
    assert_eq!(since(start).await, [row(start, 2), row(start + HOUR, 1)]);
    // From within an hour, that hour is meant whole.
    assert_eq!(since(start + HOUR + HOUR / 2).await, [row(start + HOUR, 1)]);
    noted(start + 90 * DAY + HOUR);
    refusals
        .store(&store, start + 90 * DAY + HOUR)
        .await
        .unwrap();

    let kept = since(UNIX_EPOCH).await;
    assert_eq!(
        kept,
        [row(start + HOUR, 1), row(start + 90 * DAY + HOUR, 1)]
    );
}

/// Also on a gateway that refuses nothing any more.
#[tokio::test]
async fn old_counts_go_when_nothing_new_is_refused() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let refusals = Refusals::default();
    let start = UNIX_EPOCH + 1000 * DAY;
    refusals.note(start, Some(1), Reason::Limit);
    refusals.store(&store, start).await.unwrap();

    refusals.prune(&store, start + 90 * DAY).await.unwrap();
    assert_eq!(of(&refusals, &store).await.len(), 1);
    refusals
        .prune(&store, start + 90 * DAY + HOUR)
        .await
        .unwrap();

    assert_eq!(of(&refusals, &store).await, []);
}

#[tokio::test]
async fn a_stop_stores_what_waits() {
    let home = tempfile::TempDir::new().unwrap();
    let config = format!("{ANY_PORT}\n[providers.prov]\nbase_url = \"http://127.0.0.1:1\"");
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    give_key(home.path());
    let db = TestDb::new(home.path()).await;
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/p/prov/v1/messages", served.address);
    let refused = client.post(url).header("x-api-key", "torii_x").send().await;
    assert_eq!(refused.unwrap().status().as_u16(), 401);

    let pid = i32::try_from(served.child.id()).unwrap();
    // SAFETY: a signal to a child that has not been waited for.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let ended = tokio::task::spawn_blocking(move || served.child.wait().unwrap());
    let ended = tokio::time::timeout(Duration::from_secs(30), ended).await;
    assert!(ended.expect("it did not stop").unwrap().success());

    let store = db.store().await;
    let stored = of(&Refusals::default(), &store).await;
    assert_eq!(stored, [(None, Reason::UnknownKey, 1)]);
}

#[tokio::test]
async fn statement_latency_is_paid_per_chunk_and_new_refusals_wait_for_the_next_flush() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    let store = db.store().await;
    db.execute(
        "",
        "
        CREATE FUNCTION delay_insert() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            PERFORM pg_sleep(0.010);
            RETURN NULL;
        END $$;
        CREATE TRIGGER delay_insert BEFORE INSERT ON refusals
        FOR EACH STATEMENT EXECUTE FUNCTION delay_insert();
    ",
    )
    .await;

    let now = SystemTime::now();
    let refusals = Refusals::default();
    for key in 1..=501 {
        refusals.note(now, Some(key), Reason::Limit);
    }
    let flush = refusals.store(&store, now);
    tokio::pin!(flush);
    // Poll the flush through its snapshot and into the first database call.
    tokio::select! {
        biased;
        result = &mut flush => panic!("unexpected completion: {result:?}"),
        () = std::future::ready(()) => {}
    }
    refusals.note(now, Some(1), Reason::Limit);
    refusals.note(now, Some(501), Reason::Limit);
    flush.await.unwrap();

    let persisted = of(&Refusals::default(), &store).await;
    assert_eq!(persisted.len(), 501);
    assert!(persisted.iter().all(|(_, _, count)| *count == 1));
    assert_eq!(db.rows("SELECT uid FROM hourly_batches").await.len(), 2);
    refusals.store(&store, now).await.unwrap();
    let persisted = of(&Refusals::default(), &store).await;
    assert_eq!(persisted[0].2, 2);
    assert_eq!(persisted[500].2, 2);
}

#[tokio::test]
async fn the_receipt_of_stored_refusals_is_let_go_after_a_week() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let refusals = Refusals::default();
    let now = SystemTime::now();
    let next_day = now + Duration::from_secs(86_400);
    let next_week = now + Duration::from_secs(9 * 86_400);
    for (at, left) in [(now, 1), (next_day, 2), (next_week, 1)] {
        refusals.note(at, Some(1), Reason::Limit);
        refusals.store(&store, at).await.unwrap();

        assert_eq!(db.rows("SELECT uid FROM hourly_batches").await.len(), left);
    }
}
