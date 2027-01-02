//! What only a PostgreSQL store has to get right. Each test does nothing
//! unless `TORII_TEST_DATABASE_URL` is set.

mod common;

use std::time::{Duration, SystemTime};

use common::{Cell, TestDb};
use futures_util::future::join_all;
use torii::limits::{self, Rules, parse_rule};
use torii::store::{GroupBy, LedgerRow, Scope, Store, StoreError};
use torii::usage::Usage;
use torii::wire::Wire;

/// Names that a locale would sort otherwise than by byte.
const NAMES: [&str; 5] = ["b", "a.b", "a_b", "a-b", "ab"];
const BY_BYTE: [&str; 5] = ["a-b", "a.b", "a_b", "ab", "b"];

fn row(key_id: i64, at: SystemTime, tag: Option<&str>) -> LedgerRow {
    LedgerRow {
        at,
        key_id,
        project_id: 0,
        tag: tag.map(str::to_string),
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::Opaque,
        model: None,
        status: 200,
        latency_ms: 1,
        completed: true,
        usage: Usage::default(),
        cost_usd: None,
        billable: false,
        provider_request_id: None,
    }
}

#[tokio::test]
async fn eight_stores_opened_at_once_make_one_schema() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }

    let opened = join_all((0..8).map(|_| Store::connect(db.target().unwrap()))).await;

    for store in opened {
        assert!(store.is_ok(), "{:?}", store.err());
    }
    let names = db.rows("SELECT name FROM meta ORDER BY name").await;
    let one_each = ["oldest_compatible", "schema_version"];
    assert_eq!(
        names,
        one_each.map(|name| vec![Cell::Text(name.to_string())])
    );
}

#[tokio::test]
async fn names_sort_by_byte() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    let store = db.store().await;
    for name in NAMES {
        db.add_account("prov", name, b"sealed").await;
        db.add_account(name, "one", b"sealed").await;
        store.record(row(1, SystemTime::now(), Some(name)));
    }

    for turn in 0..NAMES.len() {
        let mut order = NAMES.map(str::to_string);
        order.rotate_left(turn);
        store.set_account_order("prov", &order).await.unwrap();
    }

    let accounts = store.list_accounts(None).await.unwrap();
    let mut providers: Vec<String> = accounts.into_iter().map(|a| a.provider).collect();
    providers.dedup();
    assert_eq!(providers, ["a-b", "a.b", "a_b", "ab", "b", "prov"]);
    let report = store
        .report(GroupBy::Tag, SystemTime::UNIX_EPOCH)
        .await
        .unwrap();
    let groups: Vec<String> = report.into_iter().map(|row| row.group).collect();
    assert_eq!(groups, BY_BYTE);
}

#[tokio::test]
async fn a_newer_database_opens_while_marked_compatible() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    drop(db.store().await);
    let mark = async |name: &str, value: &str| {
        let sql = format!("UPDATE meta SET value = '{value}' WHERE name = '{name}'");
        db.execute(&sql, &sql).await;
    };
    mark("schema_version", "13").await;

    let compatible = Store::connect(db.target().unwrap()).await;
    mark("oldest_compatible", "13").await;
    let incompatible = Store::connect(db.target().unwrap()).await;

    assert!(compatible.is_ok(), "{:?}", compatible.err());
    assert!(matches!(incompatible, Err(StoreError::NewerSchema(13))));
}

/// The steps from the third on only add: a version that knows none of them goes on using the database
/// beside this one.
#[tokio::test]
async fn the_schema_is_at_version_twelve_and_version_two_may_go_on_using_it() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    db.store().await;

    let marks = db
        .rows("SELECT value FROM meta WHERE name = 'schema_version'")
        .await;
    let oldest = db
        .rows("SELECT value FROM meta WHERE name = 'oldest_compatible'")
        .await;

    assert_eq!(marks[0][0].text().unwrap(), "12");
    assert_eq!(oldest[0][0].text().unwrap(), "2");
}

#[tokio::test]
async fn usage_of_one_store_is_seen_by_another() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    let (first, second) = (db.store().await, db.store().await);
    let (key, _) = first.create_key("a", None).await.unwrap();
    let rules = [parse_rule("day:requests=1").unwrap()];
    let now = SystemTime::now();
    let check = async || {
        let rules_of = |scope, rules| Rules { scope, rules };
        let key = rules_of(Scope::Key(key.id), &rules[..]);
        let project = rules_of(Scope::Project(0), &[]);
        limits::check(&second, key, project, now).await.unwrap()
    };
    let before = check().await;

    first.record(row(key.id, now, None));
    assert!(first.flush(Duration::from_secs(10)).await);
    let after = check().await;

    assert_eq!(before, None);
    assert_eq!(after.map(|reached| reached.rule), Some(rules[0].clone()));
}

#[tokio::test]
async fn an_unreachable_server_is_unavailable_and_unnamed() {
    let db = TestDb::temporary().await;
    // Refuses connections, and no test can take it: a listener that asks for
    // any free port is never given one this low.
    let closed = "127.0.0.1:1".parse().unwrap();
    let Some(target) = db.target_through(closed) else {
        return;
    };

    let error = Store::connect(target).await.err().unwrap();

    assert!(matches!(error, StoreError::Unavailable(_)), "{error:?}");
    assert!(error.is_temporary());
    assert_eq!(
        error.to_string(),
        "the database cannot be reached: connection refused"
    );
}

/// A database from before the claims keeps its accounts and takes the steps
/// after them.
#[tokio::test]
async fn a_database_before_the_claims_keeps_its_accounts_and_takes_claims() {
    let db = TestDb::temporary().await;
    if !db.is_postgres() {
        return;
    }
    drop(db.store().await);
    db.add_account("prov", "one", b"sealed").await;
    for sql in [
        "DROP TABLE hourly_batches",
        "DROP TABLE key_days",
        "DROP FUNCTION ledger_to_key_days CASCADE",
        "DROP TABLE refresh_claims",
        "ALTER TABLE accounts DROP COLUMN deleted",
        "ALTER TABLE gateway_keys DROP COLUMN uncounted_since",
        "ALTER TABLE projects DROP COLUMN uncounted_since",
        "ALTER TABLE ledger DROP COLUMN billable",
        "ALTER TABLE ledger DROP COLUMN provider_request_id",
        "ALTER TABLE gateway_keys DROP COLUMN created_at",
        "ALTER TABLE gateway_keys DROP COLUMN expires_at",
        "ALTER TABLE gateway_keys DROP COLUMN parallel",
        "ALTER TABLE projects DROP COLUMN parallel",
        "DROP TABLE refusals",
        "DROP TABLE attempts",
        "UPDATE meta SET value = '3' WHERE name = 'schema_version'",
    ] {
        db.execute(sql, sql).await;
    }

    let store = db.store().await;

    assert_eq!(store.list_accounts(None).await.unwrap().len(), 1);
    assert!(store.claim_refresh(1, "a", 10, 20).await.unwrap());
    assert!(!store.claim_refresh(1, "b", 11, 21).await.unwrap());
}
