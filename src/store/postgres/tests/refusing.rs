//! A server that answers and cannot be used.

use std::time::{Duration, UNIX_EPOCH};

use super::*;

/// Makes the one session of `store` refuse to write, as the sessions of a
/// server that has become a standby do.
async fn demote(store: &Store) {
    let Backend::Postgres(db) = &*store.backend else {
        panic!("not a PostgreSQL store");
    };
    db.run(|conn| {
        Box::pin(async move {
            let sql = "SET default_transaction_read_only = on";
            sqlx::raw_sql(sql).execute(conn).await?;
            Ok(())
        })
    })
    .await
    .unwrap();
}

const ONE: Limits = Limits {
    connections: 1,
    ..LIMITS
};

#[tokio::test]
async fn a_connection_that_met_a_read_only_server_is_not_used_again() {
    let db = TestDb::temporary().await;
    let Some(target) = db.target() else {
        return;
    };
    let store = store_within(target, ONE).await.unwrap();
    demote(&store).await;

    let refused = store.create_key("a", None).await.err().unwrap();
    let after = store.create_key("a", None).await;

    assert!(refused.is_unavailable(), "{refused:?}");
    assert!(refused.to_string().contains("25006"), "{refused}");
    assert!(after.is_ok(), "{:?}", after.err());
}

#[tokio::test]
async fn usage_a_read_only_server_refused_is_stored_on_a_new_connection() {
    let db = TestDb::temporary().await;
    let Some(target) = db.target() else {
        return;
    };
    let store = store_within(target, ONE).await.unwrap();
    demote(&store).await;

    store.record(queued("").row);

    assert!(store.flush(Duration::from_secs(10)).await);
    let totals = store.totals(&[(Scope::Key(1), UNIX_EPOCH)]).await.unwrap();
    assert_eq!(totals[0].requests, 1);
}

#[tokio::test]
async fn codes_of_a_server_that_cannot_be_used_are_unavailable() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let pool = PgPool::connect_with(options).await.unwrap();

    // Out of a resource, a failed read or write, and read only.
    for code in ["53000", "53100", "53200", "53400", "58030", "25006"] {
        let error = raised(&pool, code).await;
        assert!(error.is_unavailable(), "{code}: {error:?}");
        // The code is kept for the log.
        assert!(error.to_string().contains(code), "{error}");
    }
    for code in ["22012", "23505", "25001", "42P01", "58P01", "XX000"] {
        let error = raised(&pool, code).await;
        assert!(!error.is_unavailable(), "{code}: {error:?}");
    }
}
