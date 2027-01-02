use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;
use crate::store::queue::{Queued, Sink};
use crate::store::{Backend, KeyChange, LedgerRow, Store, postgres, sqlite};
use crate::testdb::{Cell, TestDb};
use crate::usage::Usage;
use crate::wire::Wire;

const SOON: Duration = Duration::from_secs(20);

/// Numbers that look random and are the same in each run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: u64) -> u64 {
        let next = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = next.wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % limit
    }

    fn maybe(&mut self, limit: u64) -> Option<u64> {
        (self.below(3) > 0).then(|| self.below(limit))
    }
}

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms.unsigned_abs())
}

fn row(key_id: i64, ms: i64) -> LedgerRow {
    LedgerRow {
        at: time(ms),
        key_id,
        project_id: 1,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::AnthropicMessages,
        model: None,
        status: 200,
        latency_ms: 5,
        completed: true,
        usage: Usage::default(),
        cost_usd: None,
        billable: false,
        provider_request_id: None,
    }
}

/// A row of one of four keys within the first five days.
fn any_row(numbers: &mut Numbers) -> LedgerRow {
    let key_id = 1 + numbers.below(4) as i64;
    // Often the first or the last moment of a day.
    let within = [0, DAY_MS - 1, numbers.below(DAY_MS as u64) as i64];
    let ms = numbers.below(5) as i64 * DAY_MS + within[numbers.below(3) as usize];
    LedgerRow {
        usage: Usage {
            input: numbers.maybe(1000),
            output: numbers.maybe(1000),
            cache_read: numbers.maybe(1000),
            cache_write: numbers.maybe(1000),
            ..Usage::default()
        },
        // Quarters, whose sums are exact in any order.
        cost_usd: numbers.maybe(100).map(|n| n as f64 / 4.0),
        billable: numbers.below(2) == 1,
        ..row(key_id, ms)
    }
}

/// What the ledger itself says: the statement of before there were sums.
async fn by_rows(db: &TestDb, scope: Scope, since: i64) -> [f64; 6] {
    let (totals, uncounted) = match db.is_postgres() {
        true => (postgres::TOTALS, postgres::UNCOUNTED),
        false => (sqlite::TOTALS, sqlite::UNCOUNTED),
    };
    let (of_scope, id) = scope.condition("?");
    let of_scope = of_scope.replace('?', &id.to_string());
    let sql =
        format!("SELECT {totals}, {uncounted} FROM ledger l WHERE {of_scope} AND l.at >= {since}");
    let row = db.rows(&sql).await.remove(0);
    std::array::from_fn(|at| match row[at] {
        Cell::Int(count) => count as f64,
        Cell::Real(sum) => sum,
        ref other => panic!("no number: {other:?}"),
    })
}

/// Compares both sums with the rows, for every scope and many start times.
async fn agree(db: &TestDb, store: &Store) {
    let keys = [1, 2, 3, 4, 9].map(Scope::Key);
    let projects = [1, 2, 9].map(Scope::Project);
    let starts = [
        0,
        1,
        DAY_MS - 1,
        DAY_MS,
        DAY_MS + 1,
        4 * DAY_MS + 7,
        9 * DAY_MS,
    ];
    for scope in keys.into_iter().chain(projects) {
        let of = starts.map(|since| (scope, time(since)));
        let totals = store.totals(&of).await.unwrap();
        let uncounted = store.uncounted(&of).await.unwrap();
        for ((since, total), lacks) in starts.into_iter().zip(totals).zip(uncounted) {
            let got = [
                total.requests as f64,
                total.tokens as f64,
                total.cost_usd,
                lacks.tokens as f64,
                lacks.cost as f64,
                lacks.unpriced as f64,
            ];
            assert_eq!(got, by_rows(db, scope, since).await, "{scope:?} {since}");
        }
    }
}

async fn requests(store: &Store, key_id: i64) -> u64 {
    let of = [(Scope::Key(key_id), UNIX_EPOCH)];
    store.totals(&of).await.unwrap()[0].requests
}

async fn move_key(store: &Store, id: i64) {
    let change = KeyChange {
        project: Some("other".to_string()),
        ..KeyChange::default()
    };
    store.edit_key(id, change).await.unwrap();
}

#[tokio::test]
async fn the_sums_say_what_the_rows_say() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    store.create_project("other", None, &[]).await.unwrap();
    for n in 1..=4 {
        store.create_key(&format!("key-{n}"), None).await.unwrap();
    }
    move_key(&store, 3).await;
    let mut numbers = Numbers(7);
    for _ in 0..600 {
        store.record(any_row(&mut numbers));
    }
    assert!(store.flush(SOON).await);

    agree(&db, &store).await;
    // What a key used goes with it, and that of a deleted one stays.
    move_key(&store, 1).await;
    store.delete_key(3).await.unwrap();
    agree(&db, &store).await;
}

/// So that a check does not take longer the more requests there were.
#[tokio::test]
async fn whole_days_are_read_from_the_sums_and_the_rest_from_the_rows() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for ms in [5, DAY_MS + 5] {
        store.record(LedgerRow {
            billable: true,
            ..row(1, ms)
        });
    }
    assert!(store.flush(SOON).await);
    let sql = "UPDATE key_days SET requests = 100, uncounted_cost = 100";
    db.execute(sql, sql).await;

    for (since, expected) in [(0, 200), (1, 101), (DAY_MS, 100), (DAY_MS + 1, 1)] {
        let of = [(Scope::Key(1), time(since))];
        assert_eq!(store.totals(&of).await.unwrap()[0].requests, expected);
        assert_eq!(store.uncounted(&of).await.unwrap()[0].cost, expected);
    }
}

#[tokio::test]
async fn a_row_sent_twice_is_in_the_sums_once_and_can_be_left_out() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let queued = |uid: &str, ms| Queued {
        uid: uid.to_string(),
        row: LedgerRow {
            cost_usd: Some(0.5),
            ..row(1, ms)
        },
    };
    // On a day that the start cuts, and on a whole one.
    let rows = [("a", 10), ("b", 20), ("c", DAY_MS), ("d", DAY_MS)];
    let rows = rows.map(|(uid, ms)| queued(uid, ms));
    store.backend.insert_rows(&rows).await.unwrap();
    store.backend.insert_rows(&rows).await.unwrap();
    agree(&db, &store).await;

    for since in [0, 5] {
        let of = vec![(Scope::Key(1), since)];
        let except = ["a", "c", "not-stored"].map(str::to_string).to_vec();
        let totals = match &*store.backend {
            Backend::Sqlite(backend) => backend.totals(of, except).await,
            Backend::Postgres(backend) => backend.totals(of, except).await,
        };
        let total = crate::store::Totals::of(totals.unwrap()[0]);
        assert_eq!((total.requests, total.cost_usd), (2, 1.0), "{since}");
    }
}

/// Sets the database up as the version before the sums left it.
async fn database_before_sums(db: &TestDb) {
    let sqlite = format!(
        "{}\nPRAGMA user_version = 11;",
        sqlite::MIGRATIONS[..11].join("\n")
    );
    let postgres = format!(
        "{}\nUPDATE meta SET value = '9' WHERE name = 'schema_version';",
        postgres::MIGRATIONS[..9].join("\n")
    );
    db.execute(&sqlite, &postgres).await;
}

/// Rows with and without a mark, as versions before wrote them.
fn old_rows(name: &str) -> String {
    format!(
        "INSERT INTO ledger (at, key_id, provider, wire, status, latency_ms, completed,
             input_tokens, cost_usd, billable, uid)
         VALUES (5, 1, 'prov', 'opaque', 200, 1, TRUE, 7, 0.25, NULL, '{name}-1'),
                (86400000, 1, 'prov', 'opaque', 200, 1, TRUE, NULL, NULL, TRUE, '{name}-2'),
                (86400001, 1, 'prov', 'opaque', 200, 1, TRUE, 9, NULL, TRUE, '{name}-3'),
                (86400001, 2, 'prov', 'opaque', 200, 1, TRUE, NULL, NULL, FALSE, '{name}-4');"
    )
}

#[tokio::test]
async fn an_older_database_gets_its_sums_and_an_older_version_keeps_them() {
    let db = TestDb::temporary().await;
    database_before_sums(&db).await;
    db.execute(&old_rows("a"), &old_rows("a")).await;

    let store = db.store().await;
    agree(&db, &store).await;
    assert_eq!(requests(&store, 1).await, 3);

    // An older version has only its own statements.
    db.execute(&old_rows("b"), &old_rows("b")).await;
    agree(&db, &store).await;
    assert_eq!(requests(&store, 1).await, 6);
}

/// Another instance, of an older version, goes on storing during the upgrade.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_being_stored_when_a_server_gets_its_sums_is_in_them() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    database_before_sums(&db).await;
    let mut storing = db.hold_ledger().await;
    storing.execute(&old_rows("a")).await;
    let same = db.same();
    let starting = tokio::spawn(async move { same.store().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!starting.is_finished(), "it did not wait");

    storing.commit().await;
    let store = starting.await.unwrap();

    agree(&db, &store).await;
    assert_eq!(requests(&store, 1).await, 3);
}

/// Each takes the same days, in the opposite order of the one before.
#[tokio::test(flavor = "multi_thread")]
async fn instances_that_store_at_the_same_time_do_not_wait_for_each_other_for_ever() {
    const INSTANCES: i64 = 3;
    const TIMES: i64 = 100;
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    let first = db.store().await;
    let mut storing = Vec::new();
    for instance in 0..INSTANCES {
        let store = db.store().await;
        storing.push(tokio::spawn(async move {
            for n in 0..TIMES {
                let mut keys: Vec<i64> = (1..=40).collect();
                if (instance + n) % 2 == 0 {
                    keys.reverse();
                }
                let queued = |key: &i64| Queued {
                    uid: format!("{instance}-{n}-{key}"),
                    row: row(*key, 5),
                };
                let rows: Vec<Queued> = keys.iter().map(queued).collect();
                store.backend.insert_rows(&rows).await.unwrap();
            }
        }));
    }
    for instance in storing {
        instance.await.unwrap();
    }

    agree(&db, &first).await;
    assert_eq!(
        requests(&first, 40).await,
        (INSTANCES * TIMES).unsigned_abs()
    );
}

#[tokio::test]
async fn a_copy_of_a_sqlite_database_goes_on_with_its_sums() {
    let home = tempfile::TempDir::new().unwrap();
    let store = Store::open(&home.path().join("one.db")).await.unwrap();
    store.record(row(1, 5));
    assert!(store.flush(SOON).await);
    let Backend::Sqlite(backend) = &*store.backend else {
        unreachable!("opened as SQLite");
    };
    let db = TestDb::sqlite(home.path());
    backend
        .copy_to(&home.path().join("gateway.db"))
        .await
        .unwrap();

    let copy = db.store().await;
    copy.record(row(1, 6));
    assert!(copy.flush(SOON).await);

    agree(&db, &copy).await;
    assert_eq!(requests(&copy, 1).await, 2);
}

/// Else the planner may read the rows of the whole window for them.
#[tokio::test]
async fn sqlite_finds_the_rows_left_out_by_their_uid() {
    let store = Store::open_in_memory().await.unwrap();
    let conn = store.conn().unwrap();
    for scope in [Scope::Key(1), Scope::Project(1)] {
        let of = [(scope, 5)];
        let (sql, values) = statement(&sqlite::DIALECT, &of, true, OF_TOTALS, sqlite::TOTALS);
        let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let values = std::iter::once(0).chain(values);
        let steps = plan.query_map(rusqlite::params_from_iter(values), |row| row.get(3));
        let steps: Vec<String> = steps.unwrap().collect::<Result<_, _>>().unwrap();
        let reads = |what: &str| steps.iter().filter(|step| step.contains(what)).count();

        assert_eq!(reads("SCAN l"), 0, "{steps:?}");
        assert_eq!(reads("PRIMARY KEY (key_id=? AND day>?)"), 1, "{steps:?}");
        let cut = "ledger_by_key (key_id=? AND at>? AND at<?)";
        assert_eq!(reads(cut), 1, "{steps:?}");
        assert_eq!(reads("ledger_by_uid (uid=?)"), 1, "{steps:?}");
    }
}

/// What is deleted is gone, but for the day that the time cuts.
#[tokio::test]
async fn the_sums_of_days_whose_rows_go_are_let_go_too() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for day in 0..4 {
        for key_id in [1, 2] {
            store.record(row(key_id, day * DAY_MS + 5));
        }
    }
    assert!(store.flush(SOON).await);

    let before = time(2 * DAY_MS + 1);
    store.prune_ledger(before, 1000).await.unwrap();
    assert_eq!(store.prune_days(before, 3).await.unwrap(), 3);
    assert_eq!(store.prune_days(before, 3).await.unwrap(), 1);
    assert_eq!(store.prune_days(before, 3).await.unwrap(), 0);

    let left = db
        .rows("SELECT key_id, day FROM key_days ORDER BY key_id, day")
        .await;
    let expected = [(1, 2), (1, 3), (2, 2), (2, 3)];
    let expected = expected.map(|(key_id, day)| vec![Cell::Int(key_id), Cell::Int(day)]);
    assert_eq!(left, expected);
}

/// A listing asks about every key at once.
#[tokio::test]
async fn many_pairs_are_answered_in_their_order() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    for key_id in 1..=700 {
        for _ in 0..1 + key_id % 3 {
            store.record(LedgerRow {
                billable: true,
                ..row(key_id, 5)
            });
        }
    }
    assert!(store.flush(SOON).await);

    // From within the day, which takes the most selects.
    let of: Vec<_> = (1..=700).map(|id| (Scope::Key(id), time(1))).collect();
    let uncounted = store.uncounted(&of).await.unwrap();

    let counts: Vec<u64> = uncounted.iter().map(|count| count.cost).collect();
    let expected: Vec<u64> = (1..=700).map(|id| 1 + id % 3).collect();
    assert_eq!(counts, expected);
}
