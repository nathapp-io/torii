use super::*;

async fn checked(s: &Store) -> Vec<u8> {
    s.keep_master_check(b"check").await.unwrap()
}

#[tokio::test]
async fn a_sign_in_adds_an_enabled_chatgpt_account_after_the_others() {
    let (_db, s) = store_with(&["one", "two"]).await;
    let check = checked(&s).await;

    let account = s
        .sign_in_account("anthropic", "me", b"tokens", Some(&check))
        .await
        .unwrap();

    assert_eq!(account.kind, AccountKind::ChatGpt);
    assert!(account.enabled);
    assert_eq!(account.position, 2);
    assert_eq!(s.account_secret(account.id).await.unwrap(), b"tokens");
    assert_eq!(s.list_accounts(None).await.unwrap().pop(), Some(account));
}

#[tokio::test]
async fn a_sign_in_again_keeps_id_and_position_and_enables_the_account() {
    let (_db, s) = store_with(&[]).await;
    let check = checked(&s).await;
    let first = s
        .sign_in_account("openai", "me", b"old", Some(&check))
        .await
        .unwrap();
    s.add_account("openai", "other", b"x").await.unwrap();
    s.set_account_enabled(first.id, false, Some("ended"))
        .await
        .unwrap();

    let again = s
        .sign_in_account("openai", "me", b"new", Some(&check))
        .await
        .unwrap();

    assert_eq!((again.id, again.position), (first.id, first.position));
    assert!(again.enabled);
    assert_eq!(again.disabled_reason, None);
    assert_eq!(again.kind, AccountKind::ChatGpt);
    assert_eq!(s.account_secret(first.id).await.unwrap(), b"new");
    assert_eq!(s.list_accounts(None).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_sign_in_under_the_name_of_an_api_key_account_is_a_duplicate() {
    let (_db, s) = store_with(&["one"]).await;
    let check = checked(&s).await;

    let result = s
        .sign_in_account("anthropic", "one", b"tokens", Some(&check))
        .await;

    assert!(matches!(result, Err(StoreError::DuplicateAccount)));
    assert_eq!(s.account_secret(1).await.unwrap(), b"one");
}

#[tokio::test]
async fn a_sign_in_under_another_key_is_refused() {
    let (_db, s) = store_with(&["one"]).await;
    checked(&s).await;

    let result = s
        .sign_in_account("anthropic", "me", b"tokens", Some(b"other"))
        .await;

    assert!(matches!(result, Err(StoreError::MasterKeyChanged)));
    assert_eq!(s.list_accounts(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_refreshed_secret_replaces_the_old_one_only() {
    let (_db, s) = store_with(&[]).await;
    let check = checked(&s).await;
    let id = s
        .sign_in_account("openai", "me", b"old", Some(&check))
        .await
        .unwrap()
        .id;

    assert!(s.refreshed(id, b"old", b"new", Some(&check)).await.unwrap());
    assert_eq!(s.account_secret(id).await.unwrap(), b"new");

    assert!(
        !s.refreshed(id, b"old", b"newer", Some(&check))
            .await
            .unwrap()
    );
    assert_eq!(s.account_secret(id).await.unwrap(), b"new");
}

#[tokio::test]
async fn a_refresh_read_before_account_deletion_is_discarded() {
    let (_db, s) = store_with(&[]).await;
    let check = checked(&s).await;
    let account = s
        .sign_in_account("openai", "me", b"old", Some(&check))
        .await
        .unwrap();
    let read = s.account_secret(account.id).await.unwrap();
    s.delete_account(account.id).await.unwrap();

    assert!(
        !s.refreshed(account.id, &read, b"new", Some(&check))
            .await
            .unwrap()
    );
    assert!(s.account_secret(account.id).await.unwrap().is_empty());
}

/// `account_secret` answers for a deleted account with the empty secret. That
/// value is not a secret a refresh may store under.
#[tokio::test]
async fn a_refresh_from_the_empty_secret_of_a_deleted_account_is_discarded() {
    let (_db, s) = store_with(&[]).await;
    let check = checked(&s).await;
    let account = s
        .sign_in_account("openai", "me", b"old", Some(&check))
        .await
        .unwrap();
    s.delete_account(account.id).await.unwrap();
    let empty = s.account_secret(account.id).await.unwrap();
    assert!(empty.is_empty(), "{empty:?}");

    assert!(
        !s.refreshed(account.id, &empty, b"new", Some(&check))
            .await
            .unwrap()
    );
    assert!(s.account_secret(account.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_refresh_leaves_a_disabled_account_disabled() {
    let (_db, s) = store_with(&[]).await;
    let check = checked(&s).await;
    let id = s
        .sign_in_account("openai", "me", b"old", Some(&check))
        .await
        .unwrap()
        .id;
    s.set_account_enabled(id, false, Some("why")).await.unwrap();

    assert!(s.refreshed(id, b"old", b"new", Some(&check)).await.unwrap());

    let account = s.list_accounts(None).await.unwrap().remove(0);
    assert_eq!(
        (account.enabled, account.disabled_reason.as_deref()),
        (false, Some("why"))
    );
}
