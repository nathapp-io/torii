//! The overall deadline of the schema steps.

use super::*;
use crate::testlink::Link;

#[tokio::test]
async fn a_path_that_stops_answering_ends_the_schema_step_by_its_deadline() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let server = format!("{}:{}", options.get_host(), options.get_port());
    let server = tokio::net::lookup_host(server).await.unwrap().next();
    let link = Link::start(server.unwrap()).await;
    let other = PgPool::connect_with(options).await.unwrap();
    let mut lock = other.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(schema::SCHEMA_LOCK)
        .execute(&mut *lock)
        .await
        .unwrap();
    let limits = Limits {
        schema: Duration::from_secs(5),
        ..SHORT
    };
    let name = format!("start-{:032x}", rand::random::<u128>());
    let PgTarget(through) = db.target_through(link.address()).unwrap();
    let target = PgTarget(through.application_name(&name));
    let opening = tokio::spawn(store_within(target, limits));
    let waiting = format!(
        "SELECT COUNT(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid
         WHERE NOT l.granted AND a.application_name = '{name}'"
    );
    until(async || db.rows(&waiting).await[0][0].int() != Some(0)).await;
    link.freeze();
    // The answer to the lock is now lost on the way.
    lock.rollback().await.unwrap();

    let ended = tokio::time::timeout(Duration::from_secs(30), opening).await;
    link.cut();

    let opened = ended.expect("opening did not end").unwrap();
    let error = opened.err().unwrap();
    assert!(matches!(error, StoreError::SchemaTimedOut), "{error:?}");
    assert_eq!(
        error.to_string(),
        "bringing the database schema up to date took too long"
    );
}

#[tokio::test]
async fn cost_backfill_waits_for_ledger_writers_before_changing_the_trigger() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let old = schema::MIGRATIONS[..10].join("\n");
    db.execute(
        "",
        &format!("{old} UPDATE meta SET value = '10' WHERE name = 'schema_version'"),
    )
    .await;
    let pool = PgPool::connect_with(options).await.unwrap();
    let mut writer = pool.begin().await.unwrap();
    // A writer has opened the ledger but has not reached the old trigger yet.
    sqlx::raw_sql("LOCK TABLE ledger IN ROW EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let mut migration = pool.begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL lock_timeout = '100ms'")
        .execute(&mut *migration)
        .await
        .unwrap();
    let error = sqlx::raw_sql(schema::MIGRATIONS[10])
        .execute(&mut *migration)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("55P03")
    );
    migration.rollback().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO ledger (at,key_id,provider,wire,status,latency_ms,completed,cost_usd,uid)
                   VALUES (0,1,'prov','opaque',200,1,true,0.1,'old')",
    )
    .execute(&mut *writer)
    .await
    .unwrap();
    writer.commit().await.unwrap();
    let store = db.store().await;
    let totals = store.totals(&[(Scope::Key(1), UNIX_EPOCH)]).await.unwrap();
    assert_eq!(totals[0].cost_usd, 0.1);
}
