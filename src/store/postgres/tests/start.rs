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
