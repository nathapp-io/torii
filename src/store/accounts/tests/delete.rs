use super::*;
use crate::testdb::{Cell, TestDb};

async fn check(s: &Store) -> Vec<u8> {
    s.keep_master_check(b"check").await.unwrap()
}

async fn second_id(s: &Store, name: &str) -> i64 {
    s.list_accounts(None)
        .await
        .unwrap()
        .into_iter()
        .find(|account| account.name == name)
        .unwrap()
        .id
}

#[tokio::test]
async fn a_deleted_account_is_not_listed() {
    let (_db, s) = store_with(&[]).await;
    let id = s.add_account("anthropic", "one", b"").await.unwrap().id;
    assert!(
        s.set_account_enabled(id, false, Some("wiped"))
            .await
            .unwrap()
    );

    s.delete_account(id).await.unwrap();

    assert!(s.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_deleted_accounts_secret_is_empty() {
    let (_db, s) = store_with(&["one"]).await;

    s.delete_account(1).await.unwrap();

    assert_eq!(s.account_secret(1).await.unwrap(), b"");
}

#[tokio::test]
async fn deleting_an_unknown_account_is_no_such_account() {
    let (_db, s) = store_with(&["one"]).await;

    let result = s.delete_account(7).await;

    assert!(matches!(result, Err(StoreError::NoSuchAccount)));
    assert_eq!(s.list_accounts(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn two_deletions_at_once_leave_one_success() {
    let (_db, s) = store_with(&["one"]).await;

    let (first, second) = tokio::join!(s.delete_account(1), s.delete_account(1));

    let results = [first, second];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(StoreError::NoSuchAccount)))
            .count(),
        1
    );
}

#[tokio::test]
async fn an_api_key_name_can_be_used_again_after_a_deletion() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let secret = check(&s).await;
    let first = s.add_account("prov", "one", b"old").await.unwrap();

    s.delete_account(first.id).await.unwrap();
    let again = s
        .add_account_under_known_key("prov", "one", b"new", Some(&secret))
        .await
        .unwrap();

    assert_ne!(again.id, first.id);
    assert_eq!(again.name, "one");
}

#[tokio::test]
async fn a_chatgpt_name_can_be_signed_in_again_after_a_deletion() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let secret = check(&s).await;
    let first = s
        .sign_in_account("prov", "me", b"tokens", Some(&secret))
        .await
        .unwrap();

    s.delete_account(first.id).await.unwrap();
    let again = s
        .sign_in_account("prov", "me", b"tokens again", Some(&secret))
        .await
        .unwrap();

    assert_ne!(again.id, first.id);
    assert_eq!(again.kind, AccountKind::ChatGpt);
    assert_eq!(again.name, "me");
}

#[tokio::test]
async fn replacing_the_secret_of_a_deleted_account_is_no_such_account() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let secret = check(&s).await;
    let id = s.add_account("prov", "one", b"old").await.unwrap().id;
    s.delete_account(id).await.unwrap();

    let result = s.replace_account_secret(id, b"new", Some(&secret)).await;

    assert!(
        matches!(result, Err(StoreError::NoSuchAccount)),
        "{result:?}"
    );
    assert_eq!(s.account_secret(id).await.unwrap(), b"");
}

#[tokio::test]
async fn a_replacement_that_runs_with_a_deletion_leaves_no_secret() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let secret = check(&s).await;
    for name in ["a", "b", "c", "d"] {
        let id = s.add_account("prov", name, b"old").await.unwrap().id;

        let (deleted, replaced) = tokio::join!(
            s.delete_account(id),
            s.replace_account_secret(id, b"new", Some(&secret)),
        );

        assert!(deleted.is_ok(), "{name}: {deleted:?}");
        assert!(
            matches!(replaced, Ok(()) | Err(StoreError::NoSuchAccount)),
            "{name}: {replaced:?}"
        );
        assert_eq!(s.account_secret(id).await.unwrap(), b"", "{name}");
    }
}

#[tokio::test]
async fn replacing_the_secret_of_a_deleted_chatgpt_account_is_no_such_account() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let secret = check(&s).await;
    let id = s
        .sign_in_account("prov", "me", b"tokens", Some(&secret))
        .await
        .unwrap()
        .id;
    s.delete_account(id).await.unwrap();

    let result = s.replace_account_secret(id, b"key", Some(&secret)).await;

    assert!(
        matches!(result, Err(StoreError::NoSuchAccount)),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_deleted_account_cannot_be_enabled() {
    let (_db, s) = store_with(&["one"]).await;
    s.delete_account(1).await.unwrap();

    assert!(!s.set_account_enabled(1, true, None).await.unwrap());
}

#[tokio::test]
async fn a_deleted_account_cannot_be_disabled() {
    let (_db, s) = store_with(&["one"]).await;
    s.delete_account(1).await.unwrap();

    assert!(!s.set_account_enabled(1, false, None).await.unwrap());
}

#[tokio::test]
async fn the_order_of_the_remaining_accounts_can_be_set() {
    let (_db, s) = store_with(&["one", "two", "three"]).await;
    let id = second_id(&s, "two").await;
    s.delete_account(id).await.unwrap();

    s.set_account_order("anthropic", &order(&["three", "one"]))
        .await
        .unwrap();

    assert_eq!(
        listed(&s, Some("anthropic")).await,
        [row("anthropic", "three", 0), row("anthropic", "one", 1),]
    );
}

#[tokio::test]
async fn a_deleted_accounts_refresh_claim_is_freed() {
    let (_db, s) = store_with(&["one"]).await;
    assert!(s.claim_refresh(1, "holder", 10, i64::MAX).await.unwrap());

    s.delete_account(1).await.unwrap();

    assert!(s.claim_refresh(1, "other", 11, i64::MAX).await.unwrap());
}

#[tokio::test]
async fn a_database_of_the_previous_version_lists_its_enabled_account() {
    let db = TestDb::temporary().await;
    let id = {
        let s = db.store().await;
        let id = s.add_account("prov", "one", b"old").await.unwrap().id;
        drop(s);
        id
    };
    db.execute(
        "DROP TABLE hourly_batches; DROP TABLE key_days;
         DROP TRIGGER ledger_to_key_days;
         ALTER TABLE accounts DROP COLUMN deleted;
         ALTER TABLE gateway_keys DROP COLUMN uncounted_since;
         ALTER TABLE projects DROP COLUMN uncounted_since;
         ALTER TABLE ledger DROP COLUMN billable;
         ALTER TABLE ledger DROP COLUMN provider_request_id;
         ALTER TABLE gateway_keys DROP COLUMN created_at;
         ALTER TABLE gateway_keys DROP COLUMN expires_at;
         ALTER TABLE gateway_keys DROP COLUMN parallel;
         ALTER TABLE projects DROP COLUMN parallel;
         DROP TABLE refusals;
         DROP TABLE attempts;
         PRAGMA user_version = 6;",
        "DROP TABLE hourly_batches; DROP TABLE key_days;
         DROP FUNCTION ledger_to_key_days CASCADE;
         ALTER TABLE accounts DROP COLUMN deleted;
         ALTER TABLE gateway_keys DROP COLUMN uncounted_since;
         ALTER TABLE projects DROP COLUMN uncounted_since;
         ALTER TABLE ledger DROP COLUMN billable;
         ALTER TABLE ledger DROP COLUMN provider_request_id;
         ALTER TABLE gateway_keys DROP COLUMN created_at;
         ALTER TABLE gateway_keys DROP COLUMN expires_at;
         ALTER TABLE gateway_keys DROP COLUMN parallel;
         ALTER TABLE projects DROP COLUMN parallel;
         DROP TABLE refusals;
         DROP TABLE attempts;
         UPDATE meta SET value = '4' WHERE name = 'schema_version';",
    )
    .await;

    let s = db.store().await;
    let accounts = s.list_accounts(None).await.unwrap();

    assert_eq!(
        accounts
            .iter()
            .map(|account| (account.id, account.name.as_str(), account.enabled))
            .collect::<Vec<_>>(),
        [(id, "one", true)]
    );
}

#[tokio::test]
async fn a_deleted_accounts_row_keeps_its_marks_and_takes_a_suffix() {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    let id = s.add_account("prov", "one", b"old").await.unwrap().id;
    assert_eq!(id, 1);

    s.delete_account(id).await.unwrap();

    let rows = db
        .rows("SELECT name, enabled, deleted, disabled_reason FROM accounts WHERE id = 1")
        .await;
    assert_eq!(
        rows,
        [[
            Cell::Text("one#1".to_string()),
            Cell::Int(0),
            Cell::Int(1),
            Cell::Text("deleted by operator".to_string()),
        ]]
    );
}
