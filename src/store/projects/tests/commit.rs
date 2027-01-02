//! A change that cannot be committed is an error, and changes nothing.

use super::*;

/// A store with a project `p`, in which every change of a project succeeds and
/// its commit then fails.
async fn failing() -> (TestDb, Store) {
    let (db, s) = fresh().await;
    s.create_project("p", None, &[]).await.unwrap();
    // A check that is deferred to the commit.
    db.execute(
        "CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (
             parent_id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED
         );
         CREATE TRIGGER fail_commit AFTER UPDATE ON projects
         BEGIN INSERT INTO child VALUES (1); END;",
        "CREATE FUNCTION fail_commit() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE check_violation; END $$;
         CREATE CONSTRAINT TRIGGER fail_commit AFTER UPDATE ON projects
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_commit();",
    )
    .await;
    // `PRAGMA foreign_keys` holds for one connection, the store's own.
    if !db.is_postgres() {
        let conn = s.conn().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    }
    (db, s)
}

/// That `result` is the database's own error and the projects are as before.
async fn assert_not_stored(db: &TestDb, s: &Store, result: Result<i64, StoreError>) {
    let failed = match &result {
        Err(StoreError::Postgres(_)) => db.is_postgres(),
        Err(StoreError::Sqlite(_)) => !db.is_postgres(),
        _ => false,
    };
    assert!(failed, "{result:?}");
    let kept = &s.list_projects().await.unwrap()[1];
    assert_eq!((kept.name.as_str(), &kept.providers), ("p", &None));
    assert!(kept.enabled);
    assert_eq!(s.project_limits(kept.id).await.unwrap(), []);
}

#[tokio::test]
async fn a_disable_that_is_not_committed_is_an_error() {
    let (db, s) = failing().await;

    let result = s.set_project_enabled("p", false).await;

    assert_not_stored(&db, &s, result).await;
}

#[tokio::test]
async fn limits_that_are_not_committed_are_an_error() {
    let (db, s) = failing().await;

    let result = s.set_project_limits("p", &rules(&["day:requests=1"])).await;

    assert_not_stored(&db, &s, result).await;
}

#[tokio::test]
async fn an_edit_that_is_not_committed_is_an_error() {
    let (db, s) = failing().await;
    let only = Providers::Only(list(&["prov"]));

    let result = s.edit_project("p", Some("q"), Some(only)).await;

    assert_not_stored(&db, &s, result).await;
}

#[tokio::test]
async fn a_form_whose_commit_fails_leaves_all_fields_unchanged() {
    let (db, s) = failing().await;
    let old = s
        .project_listing()
        .await
        .unwrap()
        .pop()
        .unwrap()
        .snapshot
        .unwrap();
    let id = old.id;
    let result = s
        .save_project(
            old,
            Some("q".into()),
            Some(Providers::Only(list(&["prov"]))),
            Some(&rules(&["day:requests=10"])),
        )
        .await;
    assert_not_stored(&db, &s, result.map(|_| id)).await;
}
