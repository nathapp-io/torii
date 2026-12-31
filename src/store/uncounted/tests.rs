use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::store::{Store, StoreError};
use crate::testdb::TestDb;

mod requests;

/// A time of whole milliseconds since 1970, as the store keeps them.
const WHEN: u64 = 1_800_000_000_123;

fn at(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

async fn fresh() -> (TestDb, Store) {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    (db, store)
}

#[tokio::test]
async fn a_new_key_has_no_time_set() {
    let (_db, s) = fresh().await;
    let (_, plain) = s.create_key("a", None).await.unwrap();

    let found = s.find_key(&plain).await.unwrap().unwrap();

    assert_eq!(found.uncounted_since, None);
    assert_eq!(found.project.uncounted_since, None);
}

#[tokio::test]
async fn a_key_is_read_with_the_time_that_was_set() {
    let (_db, s) = fresh().await;
    let (key, plain) = s.create_key("a", None).await.unwrap();

    let set = s.set_key_uncounted(key.id, Some(at(WHEN))).await.unwrap();

    assert!(set);
    let found = s.find_key(&plain).await.unwrap().unwrap();
    assert_eq!(found.uncounted_since, Some(at(WHEN)));
    assert_eq!(found.project.uncounted_since, None);
}

#[tokio::test]
async fn the_time_of_a_key_can_be_taken_away() {
    let (_db, s) = fresh().await;
    let (key, plain) = s.create_key("a", None).await.unwrap();
    s.set_key_uncounted(key.id, Some(at(WHEN))).await.unwrap();

    let set = s.set_key_uncounted(key.id, None).await.unwrap();

    assert!(set);
    assert_eq!(
        s.find_key(&plain).await.unwrap().unwrap().uncounted_since,
        None
    );
}

#[tokio::test]
async fn setting_a_deleted_or_missing_key_is_false() {
    let (_db, s) = fresh().await;
    let (key, plain) = s.create_key("a", None).await.unwrap();
    s.delete_key(key.id).await.unwrap();

    assert!(!s.set_key_uncounted(key.id, Some(at(WHEN))).await.unwrap());
    assert!(
        !s.set_key_uncounted(key.id + 1, Some(at(WHEN)))
            .await
            .unwrap()
    );
    assert!(s.find_key(&plain).await.unwrap().is_none());
}

#[tokio::test]
async fn a_project_is_read_with_the_time_that_was_set() {
    let (_db, s) = fresh().await;
    s.create_project("app", None, &[]).await.unwrap();
    let (_, plain) = s.create_key_in("app", "a", None, &[]).await.unwrap();

    let id = s
        .set_project_uncounted("app", Some(at(WHEN)))
        .await
        .unwrap();

    assert_eq!(id, 2);
    let found = s.find_key(&plain).await.unwrap().unwrap();
    assert_eq!(found.project.uncounted_since, Some(at(WHEN)));
    assert_eq!(found.uncounted_since, None);
}

#[tokio::test]
async fn setting_an_unknown_project_is_no_such_project() {
    let (_db, s) = fresh().await;
    let gone = s.create_project("gone", None, &[]).await.unwrap();
    s.delete_project("gone").await.unwrap();
    let kept_name = format!("gone#{}", gone.id);

    for name in ["never", "gone", kept_name.as_str()] {
        for since in [Some(at(WHEN)), None] {
            let result = s.set_project_uncounted(name, since).await;

            assert!(
                matches!(result, Err(StoreError::NoSuchProject)),
                "{name}: {result:?}"
            );
        }
    }
}

#[tokio::test]
async fn the_key_listing_holds_the_time_of_each_key() {
    let (_db, s) = fresh().await;
    let (a, _) = s.create_key("a", None).await.unwrap();
    let (b, _) = s.create_key("b", None).await.unwrap();
    s.set_key_uncounted(b.id, Some(at(WHEN))).await.unwrap();

    let listed = s.key_listing().await.unwrap();
    let times: Vec<_> = listed
        .into_iter()
        .map(|row| (row.id, row.uncounted_since))
        .collect();

    assert_eq!(times, [(a.id, None), (b.id, Some(at(WHEN)))]);
}

#[tokio::test]
async fn the_project_listing_holds_the_time_of_each_project() {
    let (_db, s) = fresh().await;
    s.create_project("app", None, &[]).await.unwrap();
    s.set_project_uncounted("app", Some(at(WHEN)))
        .await
        .unwrap();

    let listed = s.project_listing().await.unwrap();
    let times: Vec<_> = listed
        .into_iter()
        .map(|row| (row.name, row.uncounted_since))
        .collect();

    assert_eq!(
        times,
        [
            ("app".to_string(), Some(at(WHEN))),
            ("default".to_string(), None),
        ]
    );
}

#[tokio::test]
async fn a_replaced_key_keeps_its_time() {
    let (_db, s) = fresh().await;
    let (key, old) = s.create_key("a", None).await.unwrap();
    s.set_key_uncounted(key.id, Some(at(WHEN))).await.unwrap();

    let plain = s.replace_key(key.id).await.unwrap();

    assert!(s.find_key(&old).await.unwrap().is_none());
    let found = s.find_key(&plain).await.unwrap().unwrap();
    assert_eq!(found.uncounted_since, Some(at(WHEN)));
}

/// The mark of which versions can use the database, read as a number.
async fn mark(db: &TestDb) -> Option<i64> {
    let rows = db
        .rows("SELECT value FROM meta WHERE name = 'oldest_compatible'")
        .await;
    rows[0][0].text().and_then(|text| text.parse().ok())
}

/// The mark a database of this build carries before a time is set: 5 on
/// SQLite and 2 on PostgreSQL.
fn base_mark(db: &TestDb) -> i64 {
    if db.is_postgres() { 2 } else { 5 }
}

/// The number of the step that added the setting: 8 on SQLite, 6 on
/// PostgreSQL. A build from before it would let a stopped key go on.
fn raised_mark(db: &TestDb) -> i64 {
    if db.is_postgres() { 6 } else { 8 }
}

fn set_mark(value: &str) -> String {
    format!("UPDATE meta SET value = '{value}' WHERE name = 'oldest_compatible'")
}

#[tokio::test]
async fn setting_the_time_of_a_key_raises_the_mark() {
    let (db, s) = fresh().await;
    let (key, _) = s.create_key("a", None).await.unwrap();
    assert_eq!(mark(&db).await, Some(base_mark(&db)));

    s.set_key_uncounted(key.id, Some(at(WHEN))).await.unwrap();

    assert_eq!(mark(&db).await, Some(raised_mark(&db)));
}

#[tokio::test]
async fn setting_the_time_of_a_project_raises_the_mark() {
    let (db, s) = fresh().await;
    s.create_project("app", None, &[]).await.unwrap();
    assert_eq!(mark(&db).await, Some(base_mark(&db)));

    s.set_project_uncounted("app", Some(at(WHEN)))
        .await
        .unwrap();

    assert_eq!(mark(&db).await, Some(raised_mark(&db)));
}

#[tokio::test]
async fn a_mark_above_the_step_of_the_setting_stays_as_it_is() {
    let (db, s) = fresh().await;
    let (key, plain) = s.create_key("a", None).await.unwrap();
    let high = set_mark("10");
    db.execute(&high, &high).await;

    s.set_key_uncounted(key.id, Some(at(WHEN))).await.unwrap();

    let found = s.find_key(&plain).await.unwrap().unwrap();
    assert_eq!(found.uncounted_since, Some(at(WHEN)));
    assert_eq!(mark(&db).await, Some(10));
}

#[tokio::test]
async fn allowing_the_requests_of_a_new_database_raises_nothing() {
    let (db, s) = fresh().await;
    let (key, _) = s.create_key("a", None).await.unwrap();
    s.create_project("app", None, &[]).await.unwrap();

    assert!(s.set_key_uncounted(key.id, None).await.unwrap());
    s.set_project_uncounted("app", None).await.unwrap();

    assert_eq!(mark(&db).await, Some(base_mark(&db)));
}

#[tokio::test]
async fn setting_the_time_of_a_deleted_key_raises_nothing() {
    let (db, s) = fresh().await;
    let (key, plain) = s.create_key("a", None).await.unwrap();
    s.delete_key(key.id).await.unwrap();

    assert!(!s.set_key_uncounted(key.id, Some(at(WHEN))).await.unwrap());

    assert!(s.find_key(&plain).await.unwrap().is_none());
    assert_eq!(mark(&db).await, Some(base_mark(&db)));
}

#[tokio::test]
async fn setting_the_time_of_an_unknown_project_raises_nothing() {
    let (db, s) = fresh().await;

    let result = s.set_project_uncounted("never", Some(at(WHEN))).await;

    assert!(matches!(result, Err(StoreError::NoSuchProject)));
    assert_eq!(mark(&db).await, Some(base_mark(&db)));
}

#[tokio::test]
async fn the_mark_stays_raised_after_the_time_is_taken_away() {
    let (db, s) = fresh().await;
    let (key, _) = s.create_key("a", None).await.unwrap();
    s.set_key_uncounted(key.id, Some(at(WHEN))).await.unwrap();

    s.set_key_uncounted(key.id, None).await.unwrap();

    assert_eq!(mark(&db).await, Some(raised_mark(&db)));
}
