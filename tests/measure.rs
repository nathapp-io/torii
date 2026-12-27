//! How long the totals that limits are checked against take on a large ledger.
//! Run it by hand, with `--release` and `-- --ignored --nocapture`.

mod common;

use std::time::{Duration, Instant, UNIX_EPOCH};

use common::TestDb;

/// The rows of the key that is asked about; as many again are of other keys.
const ROWS_OF_ONE_KEY: u64 = 500_000;
const CALLS: usize = 50;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const MONTH_DAYS: u32 = 30;
/// Any time will do: it is the start of the month measured.
const MONTH_START_SECS: u64 = 1_800_000_000;

/// A month of requests, stored in the order of their time: every other row is
/// of key 1, the rest are spread over fifty other keys.
async fn fill(db: &TestDb) {
    let rows = 2 * ROWS_OF_ONE_KEY;
    let start = MONTH_START_SECS * 1000;
    let step = (DAY * MONTH_DAYS).as_millis() as u64 / ROWS_OF_ONE_KEY;
    let insert = |series: &str, uid: &str| {
        format!(
            "INSERT INTO ledger (at, key_id, tag, provider, account_id, wire, model, status,
                 latency_ms, completed, input_tokens, output_tokens, cache_read_tokens,
                 cache_write_tokens, cost_usd, uid)
             {series}
             SELECT {start} + (i / 2) * {step},
                 CASE i % 2 WHEN 0 THEN 1 ELSE 2 + (i / 2) % 50 END,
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
    }
}

#[tokio::test]
#[ignore = "a measurement, not a test"]
async fn totals_for_key_on_a_million_rows() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    fill(&db).await;
    let month = UNIX_EPOCH + Duration::from_secs(MONTH_START_SECS);
    // Asked on the last day of the month, when the windows hold the most.
    let since = [month + DAY * 29, month + DAY * 23, month];

    let mut times = Vec::with_capacity(CALLS);
    for _ in 0..CALLS {
        let asked = Instant::now();
        let totals = store.totals_for_key(1, &since).await.unwrap();
        times.push(asked.elapsed());
        assert_eq!(totals[2].requests, ROWS_OF_ONE_KEY);
    }
    times.sort();

    let database = if db.is_postgres() {
        "PostgreSQL"
    } else {
        "SQLite"
    };
    println!(
        "{database}: totals_for_key, {CALLS} calls: median {:?}, slowest {:?}",
        times[CALLS / 2],
        times[CALLS - 1]
    );
}
