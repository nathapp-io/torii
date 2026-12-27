use super::*;
use crate::store::{KeyChange, Providers};

#[tokio::test]
async fn a_key_being_put_in_a_project_keeps_it_from_being_deleted() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let store = db.store().await;
    let project = store.create_project("p", None, &[]).await.unwrap();
    store.create_key("a", None).await.unwrap();
    let other = PgPool::connect_with(options).await.unwrap();
    // As a call that puts a key into a project does.
    let mut put = other.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *put)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR SHARE")
        .bind(project.id)
        .execute(&mut *put)
        .await
        .unwrap();
    sqlx::query("UPDATE gateway_keys SET project_id = $1")
        .bind(project.id)
        .execute(&mut *put)
        .await
        .unwrap();

    let deleting = tokio::spawn({
        let store = store.clone();
        async move { store.delete_project("p").await }
    });
    let blocked = format!(
        "SELECT COUNT(*) FROM pg_stat_activity
         WHERE {holder} = ANY (pg_blocking_pids(pid))"
    );
    let waited = tokio::time::timeout(Duration::from_secs(4), async {
        while db.rows(&blocked).await[0][0].int() == Some(0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    waited.await.expect("the delete does not wait");
    put.commit().await.unwrap();

    let result = deleting.await.unwrap();
    assert!(
        matches!(result, Err(StoreError::ProjectInUse)),
        "{result:?}"
    );
}

/// What a delete of a project does, held open: its row is locked, and the key
/// calls that need it wait until the statements given here are committed.
struct Holding {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pid: i32,
}

impl Holding {
    async fn project(pool: &PgPool, id: i64) -> Holding {
        Holding::row(pool, "SELECT id FROM projects WHERE id = $1 FOR UPDATE", id).await
    }

    /// What a delete of a key does, held open.
    async fn key(pool: &PgPool, id: i64) -> Holding {
        let sql = "SELECT id FROM gateway_keys WHERE id = $1 FOR UPDATE";
        Holding::row(pool, sql, id).await
    }

    async fn row(pool: &PgPool, lock: &'static str, id: i64) -> Holding {
        let mut tx = pool.begin().await.unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        sqlx::query(lock).bind(id).execute(&mut *tx).await.unwrap();
        Holding { tx, pid }
    }

    /// Once another call waits for this one, runs `sql` and commits.
    async fn commit_when_waited_for(mut self, db: &TestDb, sql: String) {
        let blocked = format!(
            "SELECT COUNT(*) FROM pg_stat_activity
             WHERE {} = ANY (pg_blocking_pids(pid))",
            self.pid
        );
        let waited = tokio::time::timeout(Duration::from_secs(4), async {
            while db.rows(&blocked).await[0][0].int() == Some(0) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        waited.await.expect("nothing waits");
        let sql = AssertSqlSafe(sql);
        sqlx::raw_sql(sql).execute(&mut *self.tx).await.unwrap();
        self.tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn a_key_call_waits_for_a_delete_of_its_project_and_then_refuses() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let store = db.store().await;
    let (key, _) = store.create_key("a", None).await.unwrap();
    let other = PgPool::connect_with(options).await.unwrap();
    for moving in [false, true] {
        let name = format!("p{moving}");
        let project = store.create_project(&name, None, &[]).await.unwrap();
        let held = Holding::project(&other, project.id).await;
        let call = tokio::spawn({
            let (store, name) = (store.clone(), name.clone());
            async move {
                if moving {
                    let change = KeyChange {
                        project: Some(name),
                        ..KeyChange::default()
                    };
                    store.edit_key(key.id, change).await
                } else {
                    store.create_key_in(&name, "b", None, &[]).await.map(drop)
                }
            }
        });

        let delete = format!(
            "UPDATE projects SET deleted = TRUE, name = name || '#' || id
             WHERE id = {}",
            project.id
        );
        held.commit_when_waited_for(&db, delete).await;

        let result = call.await.unwrap();
        assert!(
            matches!(result, Err(StoreError::NoSuchProject)),
            "{moving}: {result:?}"
        );
    }
    let keys = store.list_keys().await.unwrap();
    assert_eq!(keys, [key]);
}

#[tokio::test]
async fn an_edit_checks_the_project_the_key_is_in_when_it_is_written() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let store = db.store().await;
    let allowed = ["a".to_string()];
    let narrow = ["x".to_string()];
    let from = store
        .create_project("from", Some(&allowed), &[])
        .await
        .unwrap();
    let to = store
        .create_project("to", Some(&narrow), &[])
        .await
        .unwrap();
    let (key, _) = store.create_key_in("from", "k", None, &[]).await.unwrap();
    let other = PgPool::connect_with(options).await.unwrap();
    let held = Holding::project(&other, from.id).await;
    let editing = tokio::spawn({
        let store = store.clone();
        let change = KeyChange {
            providers: Some(Providers::Only(allowed.to_vec())),
            ..KeyChange::default()
        };
        async move { store.edit_key(key.id, change).await }
    });

    // Moved while the edit waits for the project it found the key in.
    let moved = format!("UPDATE gateway_keys SET project_id = {}", to.id);
    held.commit_when_waited_for(&db, moved).await;

    let result = editing.await.unwrap();
    assert!(
        matches!(&result, Err(StoreError::ProviderNotInProject(name)) if name == "a"),
        "{result:?}"
    );
    assert_eq!(store.list_keys().await.unwrap()[0].providers, None);
}

#[tokio::test]
async fn an_edit_waits_for_a_delete_of_its_key_and_then_refuses() {
    let db = TestDb::temporary().await;
    let Some(PgTarget(options)) = db.target() else {
        return;
    };
    let store = db.store().await;
    store.create_project("p", None, &[]).await.unwrap();
    let other = PgPool::connect_with(options).await.unwrap();
    for moving in [false, true] {
        let label = format!("k{moving}");
        let (key, _) = store.create_key(&label, None).await.unwrap();
        let held = Holding::key(&other, key.id).await;
        let editing = tokio::spawn({
            let store = store.clone();
            let change = KeyChange {
                label: Some(format!("new{moving}")),
                project: moving.then(|| "p".to_string()),
                ..KeyChange::default()
            };
            async move { store.edit_key(key.id, change).await }
        });

        let delete = format!(
            "UPDATE gateway_keys SET deleted = TRUE, label = label || '#' || id
             WHERE id = {}",
            key.id
        );
        held.commit_when_waited_for(&db, delete).await;

        let result = editing.await.unwrap();
        assert!(
            matches!(result, Err(StoreError::NoSuchKey)),
            "{moving}: {result:?}"
        );
    }
}
