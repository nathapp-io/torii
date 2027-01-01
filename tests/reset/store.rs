//! The reset in the store, beside what a running gateway writes.

use std::time::Duration;

use torii::store::StoreError;

use super::common::{TestDb, setup};
use super::support::*;

/// Waits until a transaction that has read or written `meta` waits for another
/// to end, as one does that wants a row the other has locked.
async fn until_a_row_is_waited_for(db: &TestDb) {
    let sql = "SELECT COUNT(*) FROM pg_locks w JOIN pg_locks h ON h.pid = w.pid
               WHERE NOT w.granted AND w.locktype <> 'relation'
               AND h.granted AND h.relation = 'meta'::regclass";
    let waited = tokio::time::timeout(Duration::from_secs(30), async {
        while db.rows(sql).await[0][0].int() < Some(1) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    waited.await.expect("no row is waited for");
}

#[tokio::test]
async fn a_check_value_that_was_not_judged_is_not_replaced() {
    for judged in [None, Some(&b"another"[..])] {
        let fresh = Fresh::new().await;
        fresh.store.keep_master_check(b"stored").await.unwrap();
        fresh.account("prov", "one", b"sealed").await;
        let before = fresh.contents().await;

        let reset = fresh
            .store
            .reset_master_key(b"new", judged, "why", |_, _| false)
            .await;

        assert!(
            matches!(reset, Err(StoreError::MasterKeyChanged)),
            "it was not refused"
        );
        assert_eq!(fresh.contents().await, before);
    }
}

/// On a server another instance may add an account at the same moment: one
/// that is first is discarded with the others.
#[tokio::test]
async fn an_account_added_just_before_a_reset_is_discarded_too() {
    let fresh = Fresh::new().await;
    if !fresh.db.is_postgres() {
        return;
    }
    let (db, store) = (&fresh.db, &fresh.store);
    store.keep_master_check(b"old").await.unwrap();
    fresh.account("prov", "one", b"sealed").await;
    let held = db.hold_writes("accounts").await;
    let old = Some(&b"old"[..]);
    let add = store.add_account_under_known_key("prov", "two", b"sealed", old);
    let reset = async {
        db.until_waiting("accounts", 1).await;
        store
            .reset_master_key(b"new", old, "why", |_, _| false)
            .await
    };
    let release = async {
        until_a_row_is_waited_for(db).await;
        held.release().await;
    };

    let (added, reset, ()) = tokio::join!(add, reset, release);

    let added = added.unwrap();
    reset.unwrap();
    assert!(store.account_secret(added.id).await.unwrap().is_empty());
    assert!(!store.list_accounts(None).await.unwrap()[1].enabled);
}

/// And one that comes while the reset is under way is refused.
#[tokio::test]
async fn an_account_added_during_a_reset_is_refused() {
    let fresh = Fresh::new().await;
    if !fresh.db.is_postgres() {
        return;
    }
    let (db, store) = (&fresh.db, &fresh.store);
    store.keep_master_check(b"old").await.unwrap();
    fresh.account("prov", "one", b"sealed").await;
    let held = db.hold_writes("accounts").await;
    let old = Some(&b"old"[..]);
    let reset = store.reset_master_key(b"new", old, "why", |_, _| false);
    let add = async {
        db.until_waiting("accounts", 1).await;
        store
            .add_account_under_known_key("prov", "two", b"sealed", old)
            .await
    };
    let release = async {
        until_a_row_is_waited_for(db).await;
        held.release().await;
    };

    let (reset, added, ()) = tokio::join!(reset, add, release);

    reset.unwrap();
    assert!(
        matches!(added, Err(StoreError::MasterKeyChanged)),
        "{added:?}"
    );
    assert_eq!(store.list_accounts(None).await.unwrap().len(), 1);
}

/// A secret that another instance stored after the first look at the accounts
/// is counted as kept: what is said comes from the transaction.
#[tokio::test]
async fn the_kept_secrets_are_those_the_transaction_found() {
    let fresh = Fresh::new().await;
    if !fresh.db.is_postgres() {
        return;
    }
    fresh.store.keep_master_check(&[7; 64]).await.unwrap();
    let key = fresh.new_key();
    let mut held = fresh.db.hold_writes("meta").await;
    let sealed = key.seal(b"sk-marker");
    let hex: String = sealed.iter().map(|byte| format!("{byte:02x}")).collect();
    let add = async {
        fresh.db.until_waiting("meta", 1).await;
        let sql = format!(
            "INSERT INTO accounts (provider, name, kind, secret, position)
             VALUES ('prov', 'late', 'api_key', decode('{hex}', 'hex'), 0)"
        );
        held.execute(&sql).await;
        held.commit().await;
    };

    let through = setup(fresh.path(), &fresh.db);
    let (done, ()) = tokio::join!(torii::reset::reset(through, true), add);

    let done = done.unwrap();
    assert_eq!(done.kept, 1);
    assert!(done.accounts.is_empty() && done.losing.is_empty());
}
