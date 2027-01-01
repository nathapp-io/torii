use std::time::Duration;

use super::*;
use crate::testdb::TestDb;
use futures_util::future::join_all;

mod delete;
mod sign_in;

async fn store_with(names: &[&str]) -> (TestDb, Store) {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    for name in names {
        s.add_account("anthropic", name, name.as_bytes())
            .await
            .unwrap();
    }
    (db, s)
}

async fn listed(s: &Store, provider: Option<&str>) -> Vec<(String, String, i64)> {
    s.list_accounts(provider)
        .await
        .unwrap()
        .into_iter()
        .map(|a| (a.provider, a.name, a.position))
        .collect()
}

fn row(provider: &str, name: &str, position: i64) -> (String, String, i64) {
    (provider.to_string(), name.to_string(), position)
}

fn order(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[tokio::test]
async fn known_key_check_treats_only_deleted_accounts_as_absent() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let deleted = s.add_account("prov", "gone", b"secret").await.unwrap();
    s.delete_account(deleted.id).await.unwrap();

    let accepted = s
        .add_account_under_known_key("prov", "new", b"secret", None)
        .await;
    assert!(accepted.is_ok(), "{accepted:?}");

    let live = s.add_account("prov", "live", b"secret").await.unwrap();
    s.delete_account(live.id).await.unwrap();
    let live = s
        .add_account("prov", "still-live", b"secret")
        .await
        .unwrap();
    s.delete_account(live.id).await.unwrap();
    let result = s
        .add_account_under_known_key("prov", "another", b"secret", None)
        .await;
    assert!(
        matches!(result, Err(StoreError::MasterKeyUnknown)),
        "{result:?}"
    );
}

#[tokio::test]
async fn master_check_can_be_replaced_after_all_accounts_are_deleted() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let account = s.add_account("prov", "one", b"secret").await.unwrap();
    s.keep_master_check(b"old-check").await.unwrap();
    s.delete_account(account.id).await.unwrap();

    s.replace_master_check(b"new-check").await.unwrap();

    assert_eq!(s.master_check().await.unwrap(), Some(b"new-check".to_vec()));
}

#[tokio::test]
async fn accounts_keep_insertion_order_then_follow_set_order() {
    let (_db, s) = store_with(&["one", "two", "three"]).await;
    assert_eq!(
        listed(&s, Some("anthropic")).await,
        [
            row("anthropic", "one", 0),
            row("anthropic", "two", 1),
            row("anthropic", "three", 2),
        ]
    );

    s.set_account_order("anthropic", &order(&["three", "one", "two"]))
        .await
        .unwrap();

    assert_eq!(
        listed(&s, Some("anthropic")).await,
        [
            row("anthropic", "three", 0),
            row("anthropic", "one", 1),
            row("anthropic", "two", 2),
        ]
    );
}

#[tokio::test]
async fn providers_are_ordered_and_positioned_independently() {
    let (_db, s) = store_with(&["one"]).await;
    s.add_account("openai", "one", b"x").await.unwrap();
    s.add_account("anthropic", "two", b"y").await.unwrap();

    assert_eq!(
        listed(&s, None).await,
        [
            row("anthropic", "one", 0),
            row("anthropic", "two", 1),
            row("openai", "one", 0),
        ]
    );
    assert_eq!(listed(&s, Some("openai")).await, [row("openai", "one", 0)]);
}

#[tokio::test]
async fn added_account_is_enabled_and_keeps_the_sealed_bytes() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let sealed = [0u8, 255, 1, 2];

    let account = s.add_account("anthropic", "one", &sealed).await.unwrap();

    assert_eq!(account.kind, AccountKind::ApiKey);
    assert!(account.enabled);
    assert_eq!(account.disabled_reason, None);
    assert_eq!(
        s.list_accounts(None).await.unwrap(),
        std::slice::from_ref(&account)
    );
    assert_eq!(s.account_secret(account.id).await.unwrap(), sealed);
    assert!(matches!(
        s.account_secret(account.id + 1).await,
        Err(StoreError::NoSuchAccount)
    ));
}

/// Makes the commit of a write fail: a check that is deferred to it, so the
/// statement and its returned row succeed first. `event` is `INSERT` or `UPDATE`.
async fn fail_commits(db: &TestDb, s: &Store, event: &str) {
    db.execute(
        &format!(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE child (
                 parent_id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED
             );
             CREATE TRIGGER fail_commit AFTER {event} ON accounts
             BEGIN INSERT INTO child VALUES (1); END;"
        ),
        &format!(
            "CREATE FUNCTION fail_commit() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE check_violation; END $$;
             CREATE CONSTRAINT TRIGGER fail_commit AFTER {event} ON accounts
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_commit();"
        ),
    )
    .await;
    // `PRAGMA foreign_keys` holds for one connection, the store's own.
    if !db.is_postgres() {
        let conn = s.conn().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    }
}

fn is_of_the_database(db: &TestDb, error: &StoreError) -> bool {
    match error {
        StoreError::Postgres(_) => db.is_postgres(),
        StoreError::Sqlite(_) => !db.is_postgres(),
        _ => false,
    }
}

#[tokio::test]
async fn a_failed_commit_is_an_error() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    fail_commits(&db, &s, "INSERT").await;

    let error = s.add_account("anthropic", "one", b"x").await.unwrap_err();

    assert!(is_of_the_database(&db, &error), "{error:?}");
    assert!(s.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_commit_of_a_new_secret_keeps_the_old_one() {
    let (db, s) = store_with(&["one"]).await;
    let check = s.keep_master_check(b"check").await.unwrap();
    fail_commits(&db, &s, "UPDATE").await;

    let result = s.replace_account_secret(1, b"new", Some(&check)).await;

    let error = result.unwrap_err();
    assert!(is_of_the_database(&db, &error), "{error:?}");
    assert_eq!(s.account_secret(1).await.unwrap(), b"one");
}

#[tokio::test]
async fn duplicate_name_within_a_provider_is_an_error() {
    let (_db, s) = store_with(&["one"]).await;

    let result = s.add_account("anthropic", "one", b"x").await;

    assert!(matches!(result, Err(StoreError::DuplicateAccount)));
    assert_eq!(s.list_accounts(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn accounts_added_at_once_get_places_of_their_own() {
    let db = TestDb::temporary().await;
    let stores = [db.store().await, db.store().await];
    let names = order(&["a", "b", "c", "d", "e", "f", "g", "h"]);

    let added = join_all(
        names
            .iter()
            .zip(stores.iter().cycle())
            .map(|(name, s)| s.add_account("anthropic", name, b"x")),
    )
    .await;

    let mut positions: Vec<i64> = added.into_iter().map(|a| a.unwrap().position).collect();
    positions.sort_unstable();
    assert_eq!(positions, [0, 1, 2, 3, 4, 5, 6, 7]);
}

#[tokio::test]
async fn set_order_rejects_missing_or_unknown_names() {
    let (_db, s) = store_with(&["one", "two"]).await;
    let before = listed(&s, None).await;

    for names in [
        &["two"][..],
        &["two", "one", "four"],
        &["two", "four"],
        &["two", "two"],
        &["two", "one", "one"],
        &[],
    ] {
        let result = s.set_account_order("anthropic", &order(names)).await;
        assert!(matches!(result, Err(StoreError::AccountOrder)), "{names:?}");
    }
    assert_eq!(listed(&s, None).await, before);
}

#[tokio::test]
async fn disable_records_reason_and_enable_clears_it() {
    let (_db, s) = store_with(&["one"]).await;
    let id = s.list_accounts(None).await.unwrap()[0].id;
    let state = async || {
        let account = s.list_accounts(None).await.unwrap().remove(0);
        (account.enabled, account.disabled_reason)
    };

    assert!(s.set_account_enabled(id, false, Some("401")).await.unwrap());
    assert_eq!(state().await, (false, Some("401".to_string())));

    assert!(
        s.set_account_enabled(id, true, Some("ignored"))
            .await
            .unwrap()
    );
    assert_eq!(state().await, (true, None));

    assert!(!s.set_account_enabled(id + 1, false, None).await.unwrap());
}

/// The check value is read in the transaction that writes, and locked there: a
/// change of the key waits for the secret to be stored, so it finds it. SQLite
/// has one writer at a time and needs no such care.
#[tokio::test]
async fn the_check_value_cannot_change_while_a_secret_is_written() {
    let (db, s) = store_with(&["one"]).await;
    if !db.is_postgres() {
        return;
    }
    let check = s.keep_master_check(b"check").await.unwrap();
    // The rows of the check value that another could take now.
    let free = "SELECT COUNT(*) FROM (SELECT value FROM meta WHERE name = 'master_check'
                FOR UPDATE SKIP LOCKED) AS free";

    for replacing in [false, true] {
        let held = db.hold_writes("accounts").await;
        let (store, check) = (s.clone(), check.clone());
        let written = tokio::spawn(async move {
            match replacing {
                true => store.replace_account_secret(1, b"new", Some(&check)).await,
                false => {
                    let check = Some(&check[..]);
                    let added = store.add_account_under_known_key("p", "two", b"x", check);
                    added.await.map(drop)
                }
            }
        });
        db.until_waiting("accounts", 1).await;

        assert_eq!(db.rows(free).await[0][0].int(), Some(0), "{replacing}");
        held.release().await;
        written.await.unwrap().unwrap();
        assert_eq!(db.rows(free).await[0][0].int(), Some(1), "{replacing}");
    }
}

/// A write that meets a change of the key waits for it and then sees it.
#[tokio::test]
async fn a_secret_written_during_a_change_of_the_key_is_refused() {
    let (db, s) = store_with(&["one"]).await;
    if !db.is_postgres() {
        return;
    }
    let check = s.keep_master_check(b"check").await.unwrap();
    let mut change = db.hold_writes("ledger").await;
    change
        .execute("UPDATE meta SET value = 'b3RoZXI=' WHERE name = 'master_check'")
        .await;
    let store = s.clone();
    let written = tokio::spawn(async move {
        let check = Some(&check[..]);
        store.replace_account_secret(1, b"new", check).await
    });
    let waiting = format!(
        "SELECT COUNT(*) FROM pg_stat_activity
         WHERE wait_event_type = 'Lock' AND query LIKE '%FOR SHARE' AND datname = current_database()
           AND pid IN (SELECT pid FROM pg_locks WHERE relation = '{}.meta'::regclass)",
        db.rows("SELECT current_schema()").await[0][0]
            .text()
            .unwrap()
    );
    let waited = tokio::time::timeout(Duration::from_secs(30), async {
        while db.rows(&waiting).await[0][0].int() == Some(0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    waited.await.expect("nothing waits");

    change.commit().await;

    let result = written.await.unwrap();
    assert!(
        matches!(result, Err(StoreError::MasterKeyChanged)),
        "{result:?}"
    );
    assert_eq!(s.account_secret(1).await.unwrap(), b"one");
}

#[tokio::test]
async fn an_account_without_a_secret_cannot_be_enabled() {
    let (_db, s) = store_with(&[""]).await;
    s.set_account_enabled(1, false, Some("wiped"))
        .await
        .unwrap();

    let result = s.set_account_enabled(1, true, None).await;

    assert!(
        matches!(result, Err(StoreError::NoSecret(AccountKind::ApiKey))),
        "{result:?}"
    );
    let account = s.list_accounts(None).await.unwrap().remove(0);
    assert_eq!(
        (account.enabled, account.disabled_reason.as_deref()),
        (false, Some("wiped"))
    );
    assert!(!s.set_account_enabled(2, true, None).await.unwrap());
}

#[tokio::test]
async fn an_account_is_disabled_only_while_it_holds_the_secret_that_was_read() {
    let (db, s) = store_with(&["one"]).await;
    let read = s.account_secret(1).await.unwrap();
    let sql = "UPDATE accounts SET secret = x'6f74686572'";
    let postgres = "UPDATE accounts SET secret = 'other'";
    db.execute(sql, postgres).await;

    s.disable_account_holding(1, &read, "why").await.unwrap();
    assert!(s.list_accounts(None).await.unwrap()[0].enabled);

    let now = s.account_secret(1).await.unwrap();
    s.disable_account_holding(1, &now, "why").await.unwrap();
    assert!(!s.list_accounts(None).await.unwrap()[0].enabled);
}

#[tokio::test]
async fn an_account_that_is_disabled_already_keeps_its_reason() {
    let (_db, s) = store_with(&["one"]).await;
    let secret = s.account_secret(1).await.unwrap();
    let disable = |reason| s.disable_enabled_account_holding(1, &secret, reason);
    assert!(disable("first").await.unwrap());
    assert!(!disable("second").await.unwrap());
    let accounts = s.list_accounts(None).await.unwrap();
    assert_eq!(accounts[0].disabled_reason.as_deref(), Some("first"));
}
