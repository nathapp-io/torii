//! A conversation stays on the account that answered it, which on PostgreSQL
//! is a row of the database that every instance shares.

use axum::http::header::HeaderValue;
use sha2::{Digest, Sha256};

use super::*;
use crate::testdb::Cell;

fn session() -> SessionKey {
    let mut headers = HeaderMap::new();
    headers.insert("x-session-id", HeaderValue::from_static("s"));
    session_key(&headers).unwrap()
}

fn session_named(id: &'static str) -> SessionKey {
    let mut headers = HeaderMap::new();
    headers.insert("x-session-id", HeaderValue::from_static(id));
    session_key(&headers).unwrap()
}

/// The millisecond `seconds(secs)` after the start of the fixture's clock.
fn at(secs: u64) -> i64 {
    i64::try_from(1_800_000_000 + secs).unwrap() * 1000
}

/// The account and `used_at` of the row `provider`'s conversation has, if it
/// has one. PostgreSQL only: SQLite keeps the bindings in memory.
async fn stored(f: &Fixture, provider: &str, session: &SessionKey) -> Option<(i64, i64)> {
    let digest: String = session
        .digest()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let sql = format!(
        "SELECT account_id, used_at FROM sessions
         WHERE provider = '{provider}' AND session = decode('{digest}', 'hex')"
    );
    let rows = f.db.rows(&sql).await;
    let row = rows.first()?;
    Some((row[0].int().unwrap(), row[1].int().unwrap()))
}

/// Waits for the bindings this pool has begun to be in the database.
async fn settled(pool: &Pool) {
    assert!(pool.settled(seconds(10)).await, "the writes did not end");
}

#[tokio::test]
async fn a_bound_account_goes_first_unless_it_is_resting_or_disabled() {
    let f = fixture().await;
    let three = f.store.add_account("prov", "three", b"3").await.unwrap().id;
    let session = session();
    let names = async || -> Vec<String> {
        let bound = f.pool.bound("prov", &session).await;
        let found = f.pool.candidates("prov", PLAIN, bound).await.unwrap();
        found.into_iter().map(|account| account.name).collect()
    };
    assert_eq!(names().await, ["one", "two", "three"]);

    f.pool.bind("prov", &session, None, three);
    assert_eq!(names().await, ["three", "one", "two"]);
    f.pool
        .report(f.pool.taken(three), &retry(Some(seconds(10))))
        .unwrap();
    assert_eq!(names().await, ["one", "two", "three"]);
    f.clock.advance(seconds(10));
    assert_eq!(names().await, ["three", "one", "two"]);
    f.store
        .set_account_enabled(three, false, None)
        .await
        .unwrap();
    assert_eq!(names().await, ["one", "two"]);
}

/// A binding that another request moved since this one read it leaves that
/// move standing.
#[tokio::test]
async fn a_binding_that_read_one_account_leaves_another() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let session = session();
    f.pool.bind("prov", &session, None, f.two);
    settled(&f.pool).await;

    f.pool.bind("prov", &session, Some(f.one), f.one);
    settled(&f.pool).await;

    let row = stored(&f, "prov", &session).await;
    assert_eq!(row, Some((f.two, at(0))));
}

/// An expired row is written, whatever account it names and whatever the
/// request read, also when the cleaning is not due and has not deleted it.
#[tokio::test]
async fn an_expired_binding_is_written_whatever_it_names() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let session = session();
    f.pool.bind("prov", &session, None, f.two);
    settled(&f.pool).await;
    // This write cleans, so that none is due ten seconds later.
    f.clock.advance(seconds(3590));
    f.pool.bind("prov", &session_named("other"), None, f.two);
    settled(&f.pool).await;
    f.clock.advance(seconds(10));
    assert_eq!(stored(&f, "prov", &session).await, Some((f.two, at(0))));

    f.pool.bind("prov", &session, Some(f.one), f.one);
    settled(&f.pool).await;

    let row = stored(&f, "prov", &session).await;
    assert_eq!(row, Some((f.one, at(3600))));
}

/// A binding that still names the account that answered is not written again a
/// minute later.
#[tokio::test]
async fn a_binding_a_minute_apart_leaves_its_time_alone() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let session = session();
    f.pool.bind("prov", &session, None, f.one);
    settled(&f.pool).await;

    f.clock.advance(seconds(60));
    f.pool.bind("prov", &session, Some(f.one), f.one);
    settled(&f.pool).await;

    let row = stored(&f, "prov", &session).await;
    assert_eq!(row, Some((f.one, at(0))));
}

/// A binding unchanged for five minutes is written again, at the time of that
/// use.
#[tokio::test]
async fn a_binding_five_minutes_old_is_written_again() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let session = session();
    f.pool.bind("prov", &session, None, f.one);
    settled(&f.pool).await;

    f.clock.advance(seconds(300));
    f.pool.bind("prov", &session, Some(f.one), f.one);
    settled(&f.pool).await;

    let row = stored(&f, "prov", &session).await;
    assert_eq!(row, Some((f.one, at(300))));
}

/// A write by an instance that has not cleaned up for a minute deletes the
/// rows that have expired.
#[tokio::test]
async fn a_write_deletes_the_rows_that_have_expired() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let old = session_named("old");
    f.pool.bind("prov", &old, None, f.two);
    settled(&f.pool).await;

    f.clock.advance(seconds(3600 + 60));
    let other = session_named("other");
    f.pool.bind("prov", &other, None, f.one);
    settled(&f.pool).await;

    assert_eq!(stored(&f, "prov", &old).await, None);
    assert_eq!(stored(&f, "prov", &other).await, Some((f.one, at(3660))));
}

/// `settled` waits for the writes that were under way when it was asked: one of
/// another conversation that began later and ended sooner does not stand for
/// them.
#[tokio::test]
async fn settled_waits_for_the_writes_it_saw_and_not_for_a_later_one() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let blocked = session_named("blocked");
    let later = session_named("later");
    f.pool.bind("prov", &blocked, None, f.one);
    settled(&f.pool).await;

    // The row of the conversation is held, so its next write waits, while a
    // write of another conversation goes on and ends.
    let digest: String = blocked
        .digest()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let held =
        f.db.hold_row(&format!(
            "SELECT session FROM sessions WHERE session = decode('{digest}', 'hex') FOR UPDATE"
        ))
        .await;
    f.pool.bind("prov", &blocked, None, f.two);

    let wait = f.pool.settled(Duration::from_millis(500));
    let after = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        f.pool.bind("prov", &later, None, f.one);
    };
    let (in_time, ()) = tokio::join!(wait, after);

    // The write of the other conversation did end while the held one waited.
    assert_eq!(stored(&f, "prov", &later).await, Some((f.one, at(0))));
    held.release().await;

    assert!(
        !in_time,
        "settled said the writes had ended while the held one had not"
    );
    assert!(f.pool.settled(seconds(10)).await, "the writes did not end");
}

/// Two bindings of one conversation run one after the other: the second reads
/// what the first is still writing, and its account is the one left.
#[tokio::test]
async fn a_second_binding_of_one_conversation_is_the_one_left() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let session = session();
    let held = f.db.hold_writes("sessions").await;

    f.pool.bind("prov", &session, None, f.one);
    f.db.until_waiting("sessions", 1).await;
    assert_eq!(f.pool.bound("prov", &session).await, Some(f.one));
    f.pool.bind("prov", &session, Some(f.one), f.two);
    held.release().await;

    settled(&f.pool).await;
    let row = stored(&f, "prov", &session).await;
    assert_eq!(row, Some((f.two, at(0))));
}

/// A binding that queued behind another one does not change the account being
/// written: that conversation's first write still stands, and the account the
/// slot names is the one of the write under way.
#[tokio::test]
async fn a_queued_binding_leaves_the_account_being_written() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let session = session();
    let held = f.db.hold_writes("sessions").await;

    // Two requests that opened the conversation, neither having read a row.
    f.pool.bind("prov", &session, None, f.one);
    f.db.until_waiting("sessions", 1).await;
    f.pool.bind("prov", &session, None, f.two);
    assert_eq!(f.pool.bound("prov", &session).await, Some(f.one));
    held.release().await;

    settled(&f.pool).await;
    let row = stored(&f, "prov", &session).await;
    assert_eq!(row, Some((f.one, at(0))));
}

/// The table holds the SHA-256 of the session's id, never the id.
#[tokio::test]
async fn the_stored_session_is_the_hash_of_the_id() {
    let f = fixture().await;
    if !f.db.is_postgres() {
        return;
    }
    let session = session_named("conversation-7");
    f.pool.bind("prov", &session, None, f.one);
    settled(&f.pool).await;

    let digest: [u8; 32] = Sha256::digest(b"conversation-7").into();
    let rows = f.db.rows("SELECT session FROM sessions").await;

    assert_eq!(session.digest(), &digest);
    assert_eq!(rows, [vec![Cell::Bytes(digest.to_vec())]]);
}
