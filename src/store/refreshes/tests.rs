use futures_util::future::join_all;

use super::*;
use crate::testdb::TestDb;

async fn store() -> (TestDb, Store) {
    let db = TestDb::temporary().await;
    let s = db.store().await;
    (db, s)
}

#[tokio::test]
async fn a_second_holder_waits_while_the_claim_stands() {
    let (_db, s) = store().await;

    assert!(s.claim_refresh(1, "a", 1000, 2000).await.unwrap());
    assert!(!s.claim_refresh(1, "b", 1500, 2500).await.unwrap());
    assert!(!s.claim_refresh(1, "a", 1999, 2999).await.unwrap());
}

#[tokio::test]
async fn a_claim_that_has_ended_can_be_taken_by_anyone() {
    let (_db, s) = store().await;
    assert!(s.claim_refresh(1, "a", 1000, 2000).await.unwrap());

    assert!(s.claim_refresh(1, "b", 2000, 3000).await.unwrap());
    assert!(s.claim_refresh(1, "b", 3000, 4000).await.unwrap());
    assert!(!s.claim_refresh(1, "a", 3500, 4500).await.unwrap());
}

#[tokio::test]
async fn a_released_claim_can_be_taken() {
    let (_db, s) = store().await;
    assert!(s.claim_refresh(1, "a", 1000, 2000).await.unwrap());

    s.release_refresh(1, "a").await.unwrap();

    assert!(s.claim_refresh(1, "b", 1001, 2001).await.unwrap());
}

#[tokio::test]
async fn a_release_by_another_holder_leaves_the_claim() {
    let (_db, s) = store().await;
    assert!(s.claim_refresh(1, "a", 1000, 2000).await.unwrap());

    s.release_refresh(1, "b").await.unwrap();

    assert!(!s.claim_refresh(1, "c", 1001, 2001).await.unwrap());
}

#[tokio::test]
async fn claims_are_per_account() {
    let (_db, s) = store().await;
    assert!(s.claim_refresh(1, "a", 1000, 2000).await.unwrap());
    assert!(s.claim_refresh(2, "b", 1000, 2000).await.unwrap());
}

#[tokio::test]
async fn of_eight_holders_at_once_one_gets_the_claim() {
    let db = TestDb::temporary().await;
    let stores = [db.store().await, db.store().await];

    let results = join_all(stores.iter().cycle().take(8).enumerate().map(|(i, s)| {
        let holder = format!("holder-{i}");
        async move { s.claim_refresh(1, &holder, 1000, 5000).await.unwrap() }
    }))
    .await;

    assert_eq!(results.iter().filter(|won| **won).count(), 1, "{results:?}");
}

#[tokio::test]
async fn an_ended_mark_outlasts_every_claim_and_a_new_sign_in_removes_it() {
    let (_db, s) = store().await;
    let check = s.keep_master_check(b"check").await.unwrap();
    let account = s
        .sign_in_account("p", "n", b"one", Some(&check))
        .await
        .unwrap();
    s.mark_refresh_ended(account.id, b"one").await.unwrap();

    assert!(
        !s.claim_refresh(account.id, "b", i64::MAX - 1, i64::MAX)
            .await
            .unwrap()
    );
    let (_, secret, ended) = s.account_state(account.id).await.unwrap().unwrap();
    assert_eq!((secret, ended), (b"one".to_vec(), true));

    s.sign_in_account("p", "n", b"two", Some(&check))
        .await
        .unwrap();
    let (_, _, ended) = s.account_state(account.id).await.unwrap().unwrap();
    assert!(!ended);
}

#[tokio::test]
async fn enabling_an_account_keeps_the_ended_mark() {
    let (_db, s) = store().await;
    let check = s.keep_master_check(b"check").await.unwrap();
    let account = s
        .sign_in_account("p", "n", b"one", Some(&check))
        .await
        .unwrap();
    s.mark_refresh_ended(account.id, b"one").await.unwrap();
    s.set_account_enabled(account.id, false, Some("x"))
        .await
        .unwrap();
    s.set_account_enabled(account.id, true, None).await.unwrap();
    let (_, _, ended) = s.account_state(account.id).await.unwrap().unwrap();
    assert!(ended);
}

#[tokio::test]
async fn an_api_key_cannot_replace_the_secret_of_a_chatgpt_account() {
    let (_db, s) = store().await;
    let check = s.keep_master_check(b"check").await.unwrap();
    let account = s
        .sign_in_account("p", "n", b"one", Some(&check))
        .await
        .unwrap();

    let result = s
        .replace_account_secret(account.id, b"key", Some(&check))
        .await;

    assert!(matches!(result, Err(StoreError::ChatGptAccount)));
    assert_eq!(s.account_secret(account.id).await.unwrap(), b"one");
}

#[tokio::test]
async fn an_issuer_fence_outlasts_expiry_but_not_a_replacement_sign_in() {
    let (_db, s) = store().await;
    let check = s.keep_master_check(b"check").await.unwrap();
    let account = s
        .sign_in_account("p", "n", b"one", Some(&check))
        .await
        .unwrap();
    let id = account.id;
    assert!(s.claim_refresh(id, "owner", 1000, 2000).await.unwrap());
    assert!(!s.fence_refresh(id, "other", b"one", 1001).await.unwrap());
    assert!(!s.fence_refresh(id, "owner", b"wrong", 1001).await.unwrap());
    assert!(s.fence_refresh(id, "owner", b"one", 1001).await.unwrap());
    let (_, _, fenced) = s.account_state(id).await.unwrap().unwrap();
    assert!(fenced);
    assert!(!s.claim_refresh(id, "peer", 100_000, 190_000).await.unwrap());
    assert!(
        !s.claim_refresh(id, "peer", i64::MAX, i64::MAX)
            .await
            .unwrap()
    );
    s.sign_in_account("p", "n", b"two", Some(&check))
        .await
        .unwrap();
    let (_, secret, fenced) = s.account_state(id).await.unwrap().unwrap();
    assert!(!fenced);
    assert_eq!(secret, b"two");
    assert!(s.claim_refresh(id, "peer", 100_000, 190_000).await.unwrap());
    // A delayed fence or refusal from the old exchange cannot block the new one.
    assert!(!s.fence_refresh(id, "owner", b"one", 1001).await.unwrap());
    s.mark_refresh_ended(id, b"one").await.unwrap();
    assert!(!s.account_state(id).await.unwrap().unwrap().2);
}

#[tokio::test]
async fn an_expired_claim_cannot_be_fenced_even_by_its_former_holder() {
    let (_db, s) = store().await;
    let check = s.keep_master_check(b"check").await.unwrap();
    let id = s
        .sign_in_account("p", "n", b"one", Some(&check))
        .await
        .unwrap()
        .id;
    assert!(s.claim_refresh(id, "owner", 1000, 2000).await.unwrap());
    assert!(!s.fence_refresh(id, "owner", b"one", 2000).await.unwrap());
    assert!(s.claim_refresh(id, "peer", 2000, 3000).await.unwrap());
}

#[tokio::test]
async fn storing_the_new_tokens_removes_the_fence_of_their_refresh() {
    let (_db, s) = store().await;
    let check = s.keep_master_check(b"check").await.unwrap();
    let account = s.sign_in_account("p", "n", b"one", Some(&check)).await;
    let id = account.unwrap().id;
    assert!(s.claim_refresh(id, "owner", 1000, 2000).await.unwrap());
    assert!(s.fence_refresh(id, "owner", b"one", 1001).await.unwrap());

    // One that stores nothing leaves it.
    assert!(
        !s.refreshed(id, b"other", b"two", Some(&check))
            .await
            .unwrap()
    );
    assert!(s.account_state(id).await.unwrap().unwrap().2);
    assert!(s.refreshed(id, b"one", b"two", Some(&check)).await.unwrap());

    let state = s.account_state(id).await.unwrap().unwrap();
    assert_eq!(state, (true, b"two".to_vec(), false));
}
