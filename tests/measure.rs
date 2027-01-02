//! How long the totals that limits are checked against take on a large ledger.
//! Run it by hand, with `--release` and `-- --ignored --nocapture`.

mod common;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::TestDb;
use torii::store::{DEFAULT_PROJECT, LedgerRow, Scope, Store};
use torii::usage::Usage;
use torii::wire::Wire;

/// The rows of the project that is asked about; as many again are of others.
const ROWS_OF_THE_PROJECT: u64 = 500_000;
const KEYS_OF_THE_PROJECT: i64 = 10;
const OTHER_KEYS: i64 = 50;
const ROWS_OF_ONE_KEY: u64 = ROWS_OF_THE_PROJECT / KEYS_OF_THE_PROJECT as u64;
const CALLS: usize = 50;
const CHECKS_AT_ONCE: usize = 16;
/// As many as may wait at once.
const ROWS_STORED: i64 = 10_000;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const MONTH_DAYS: u32 = 30;
/// Any midnight will do, as all windows begin at one: it is the start of the
/// month measured.
const MONTH_START_SECS: u64 = 1_800_057_600;

/// The project measured and the first of its keys.
async fn keys(store: &Store) -> (i64, i64) {
    let project = store.create_project("measured", None, &[]).await.unwrap();
    let mut ids = Vec::new();
    for n in 0..KEYS_OF_THE_PROJECT + OTHER_KEYS {
        let name = if n < KEYS_OF_THE_PROJECT {
            "measured"
        } else {
            DEFAULT_PROJECT
        };
        let label = format!("k{n}");
        let made = store.create_key_in(name, &label, None, &[]);
        ids.push(made.await.unwrap().0.id);
    }
    // `fill` counts on ids that follow one another.
    let first = ids[0];
    assert!(ids.iter().copied().eq(first..first + ids.len() as i64));
    (project.id, first)
}

/// A month of requests, stored in the order of their time: every other row is
/// of one of the project's keys, the rest of one of the others.
async fn fill(db: &TestDb, first_key: i64) {
    let rows = 2 * ROWS_OF_THE_PROJECT;
    let start = MONTH_START_SECS * 1000;
    let step = (DAY * MONTH_DAYS).as_millis() as u64 / ROWS_OF_THE_PROJECT;
    let other = first_key + KEYS_OF_THE_PROJECT;
    let insert = |series: &str, uid: &str| {
        format!(
            "INSERT INTO ledger (at, key_id, tag, provider, account_id, wire, model, status,
                 latency_ms, completed, input_tokens, output_tokens, cache_read_tokens,
                 cache_write_tokens, cost_usd, uid)
             {series}
             SELECT {start} + (i / 2) * {step},
                 CASE i % 2 WHEN 0 THEN {first_key} + (i / 2) % {KEYS_OF_THE_PROJECT}
                     ELSE {other} + (i / 2) % {OTHER_KEYS} END,
                 NULL, 'prov', 1, 'openai-chat', 'example-model', 200, 800, TRUE,
                 1000, 200, 0, 0, 0.001, {uid}
             FROM n"
        )
    };
    let sqlite = insert(
        &format!(
            "WITH RECURSIVE n(i) AS
                 (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < {rows} - 1)"
        ),
        "printf('%022d', i)",
    );
    let postgres = insert(
        &format!("WITH n AS (SELECT generate_series(0, {rows} - 1)::bigint AS i)"),
        "lpad(i::text, 22, '0')",
    );
    db.execute(&sqlite, &postgres).await;
    // As the server's own upkeep leaves a table that has been in use.
    if db.is_postgres() {
        db.execute("", "VACUUM ANALYZE ledger").await;
        db.execute("", "VACUUM ANALYZE gateway_keys").await;
    }
}

/// The starts of the windows on the last day of the month, when they hold the
/// most.
fn windows() -> [SystemTime; 3] {
    let month = UNIX_EPOCH + Duration::from_secs(MONTH_START_SECS);
    [month + DAY * 29, month + DAY * 23, month]
}

fn database(db: &TestDb) -> &'static str {
    match db.is_postgres() {
        true => "PostgreSQL",
        false => "SQLite",
    }
}

/// How long another key waits while one key's limits are checked all the time,
/// and how long rows take to be stored.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, not a test"]
async fn other_work_beside_the_checks_of_a_million_rows() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let (_, first_key) = keys(&store).await;
    fill(&db, first_key).await;
    let (_, other) = store.create_key("other", None).await.unwrap();
    let database = database(&db);

    let row = |key_id| LedgerRow {
        at: SystemTime::now(),
        key_id,
        project_id: 1,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::OpenAiChat,
        model: None,
        status: 200,
        latency_ms: 800,
        completed: true,
        usage: Usage::default(),
        cost_usd: None,
        billable: true,
        provider_request_id: None,
    };
    let asked = Instant::now();
    for n in 0..ROWS_STORED {
        store.record(row(first_key + n % KEYS_OF_THE_PROJECT));
    }
    assert!(store.flush(Duration::from_secs(60)).await);
    let took = asked.elapsed();
    println!("{database}: {ROWS_STORED} rows stored in {took:?}");

    let busy: Vec<_> = (0..CHECKS_AT_ONCE)
        .map(|_| {
            let store = store.clone();
            let of = windows().map(|since| (Scope::Key(first_key), since));
            tokio::spawn(async move {
                loop {
                    store.totals(&of).await.unwrap();
                }
            })
        })
        .collect();
    let mut times = Vec::with_capacity(CALLS);
    for _ in 0..CALLS {
        let asked = Instant::now();
        store.find_key(&other).await.unwrap();
        times.push(asked.elapsed());
    }
    busy.iter().for_each(|checks| checks.abort());
    times.sort();
    println!(
        "{database}: another key beside {CHECKS_AT_ONCE} checks: median {:?}, slowest {:?}",
        times[CALLS / 2],
        times[CALLS - 1]
    );
}

#[tokio::test]
#[ignore = "a measurement, not a test"]
async fn totals_on_a_million_rows() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let (project, first_key) = keys(&store).await;
    fill(&db, first_key).await;
    let since = windows();
    let database = database(&db);

    for (scope, rows) in [
        (Scope::Key(first_key), ROWS_OF_ONE_KEY),
        (Scope::Project(project), ROWS_OF_THE_PROJECT),
    ] {
        let of = since.map(|since| (scope, since));
        let mut times = Vec::with_capacity(CALLS);
        for _ in 0..CALLS {
            let asked = Instant::now();
            let totals = store.totals(&of).await.unwrap();
            times.push(asked.elapsed());
            assert_eq!(totals[2].requests, rows);
        }
        times.sort();

        println!(
            "{database}: totals, {scope:?}, {rows} rows, {CALLS} calls: \
             median {:?}, slowest {:?}",
            times[CALLS / 2],
            times[CALLS - 1]
        );
    }
}
