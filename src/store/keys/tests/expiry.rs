//! When a key was made and until when it works.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::store::{KeyChange, KeyTimes, Store, StoreError};
use crate::testdb::TestDb;

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

async fn fresh() -> (TestDb, Store) {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    (db, store)
}

/// The oldest version that may use the database.
async fn mark(db: &TestDb) -> i64 {
    let sql = "SELECT value FROM meta WHERE name = 'oldest_compatible'";
    db.rows(sql).await[0][0].text().unwrap().parse().unwrap()
}

/// Of the step that added the expiry, and before anything raised it.
fn marks(db: &TestDb) -> (i64, i64) {
    if db.is_postgres() { (7, 2) } else { (9, 5) }
}

fn until(expires: Option<SystemTime>) -> KeyChange {
    KeyChange {
        expires: Some(expires),
        ..KeyChange::default()
    }
}

#[tokio::test]
async fn a_key_is_made_with_its_times() {
    let (db, s) = fresh().await;
    let times = KeyTimes {
        created: Some(at(100)),
        expires: Some(at(200)),
    };

    let made = s.create_key_at("default", "a", None, &[], times).await;

    let found = s.find_key(&made.unwrap().1).await.unwrap().unwrap();
    assert_eq!(found.expires_at, Some(at(200)));
    let listed = s.key_listing().await.unwrap().remove(0);
    assert_eq!(listed.created_at, Some(at(100)));
    assert_eq!(listed.expires_at, Some(at(200)));
    assert_eq!(mark(&db).await, marks(&db).0);
}

#[tokio::test]
async fn an_expiry_is_set_and_taken_away_and_the_rest_stays() {
    let (db, s) = fresh().await;
    let (key, plain) = s.create_key("a", None).await.unwrap();
    s.edit_key(key.id, until(None)).await.unwrap();
    assert_eq!(mark(&db).await, marks(&db).1, "nothing was restricted yet");

    s.edit_key(key.id, until(Some(at(300)))).await.unwrap();
    let rename = KeyChange {
        label: Some("b".to_string()),
        ..KeyChange::default()
    };
    s.edit_key(key.id, rename).await.unwrap();
    let kept = s.find_key(&plain).await.unwrap().unwrap();
    s.edit_key(key.id, until(None)).await.unwrap();
    let gone = s.find_key(&plain).await.unwrap().unwrap();

    assert_eq!(kept.expires_at, Some(at(300)));
    assert_eq!(
        (kept.key.label.as_str(), gone.key.label.as_str()),
        ("b", "b")
    );
    assert_eq!(gone.expires_at, None);
    // An older version might still find a date that was set meanwhile.
    assert_eq!(mark(&db).await, marks(&db).0, "it is never lowered");
}

#[tokio::test]
async fn a_replaced_key_keeps_its_expiry_and_a_deleted_one_takes_none() {
    let (db, s) = fresh().await;
    let (key, _) = s.create_key("a", None).await.unwrap();
    s.edit_key(key.id, until(Some(at(300)))).await.unwrap();
    let plain = s.replace_key(key.id).await.unwrap();
    let found = s.find_key(&plain).await.unwrap().unwrap();
    assert_eq!(found.expires_at, Some(at(300)));
    let (other, _) = s.create_key("b", None).await.unwrap();
    s.delete_key(other.id).await.unwrap();
    let low = "UPDATE meta SET value = '1' WHERE name = 'oldest_compatible'";
    db.execute(low, low).await;

    let refused = s.edit_key(other.id, until(Some(at(1)))).await;

    assert!(matches!(refused, Err(StoreError::NoSuchKey)));
    assert_eq!(mark(&db).await, 1, "nothing was changed");
}
