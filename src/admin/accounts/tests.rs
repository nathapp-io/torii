use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use futures_util::FutureExt;

use super::{enable, replace_secret};
use crate::AppState;
use crate::clock::SystemClock;
use crate::config::Config;
use crate::pool::{Outcome, Pool};
use crate::secret::MasterKey;
use crate::testdb::TestDb;

#[tokio::test]
async fn enable_is_finished_for_a_caller_that_leaves() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let account = store.add_account("prov", "one", b"sealed").await.unwrap();
    let id = account.id;
    store.set_account_enabled(id, false, None).await.unwrap();
    let clock = Arc::new(SystemClock);
    let pool = Arc::new(Pool::new(store.clone(), clock.clone()));
    let quota = Outcome::Quota { retry_after: None };
    pool.report(pool.taken(id), &quota).unwrap();
    let state = AppState {
        config: Arc::new(Config::parse("").unwrap()),
        store: store.clone(),
        master: Arc::new(MasterKey::generate()),
        master_check: None,
        clock,
        pool: pool.clone(),
        http: crate::http_client().unwrap(),
        slowdown: Arc::default(),
    };
    // So that the store write is still waiting when the caller leaves.
    let held = match db.is_postgres() {
        true => db.hold_writes("accounts").await,
        false => db.hold_ledger().await,
    };

    let left = enable(State(state), Path(id.to_string())).now_or_never();
    held.release().await;

    assert!(left.is_none(), "it ended before the caller left");
    let finished = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let accounts = store.list_accounts(None).await.unwrap();
            if accounts[0].enabled && pool.cooling_until(id).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    finished
        .await
        .expect("the account is not enabled and awake");
}

/// The cooldown was about the old secret, so it goes with it.
#[tokio::test]
async fn replacing_ends_the_cooldown_for_a_caller_that_leaves() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let master = MasterKey::generate();
    let check = store
        .keep_master_check(&master.seal(b"check"))
        .await
        .unwrap();
    let account = store.add_account("prov", "one", b"sealed").await.unwrap();
    let id = account.id;
    let clock = Arc::new(SystemClock);
    let pool = Arc::new(Pool::new(store.clone(), clock.clone()));
    let quota = Outcome::Quota { retry_after: None };
    pool.report(pool.taken(id), &quota).unwrap();
    let state = AppState {
        config: Arc::new(Config::parse("").unwrap()),
        store: store.clone(),
        master: Arc::new(master),
        master_check: Some(check.into()),
        clock,
        pool: pool.clone(),
        http: crate::http_client().unwrap(),
        slowdown: Arc::default(),
    };
    let held = match db.is_postgres() {
        true => db.hold_writes("accounts").await,
        false => db.hold_ledger().await,
    };

    let secret = "sk-new".to_string();
    let left = replace_secret(&state, id, secret, "cli").now_or_never();
    held.release().await;

    assert!(left.is_none(), "it ended before the caller left");
    let finished = tokio::time::timeout(Duration::from_secs(60), async {
        while pool.cooling_until(id).is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    finished.await.expect("the account is not awake");
    assert_ne!(store.account_secret(id).await.unwrap(), b"sealed");
}
