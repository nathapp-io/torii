use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use futures_util::FutureExt;

use super::{add_account, enable, replace_secret};
use crate::AppState;
use crate::admin::NewAccount;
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
        arrival: Default::default(),
        store: store.clone(),
        master: Arc::new(crate::sealer::Sealer::new(MasterKey::generate(), false)),
        master_check: None,
        clock,
        pool: pool.clone(),
        http: crate::http_client().unwrap(),
        slowdown: Arc::default(),
        retries: Default::default(),
        load: Arc::default(),
        refusals: Arc::default(),
        attempts: Arc::default(),
        requests: Arc::default(),
        alerts: Arc::default(),
        chatgpt: Arc::default(),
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
        arrival: Default::default(),
        store: store.clone(),
        master: Arc::new(crate::sealer::Sealer::new(master, false)),
        master_check: Some(check.into()),
        clock,
        pool: pool.clone(),
        http: crate::http_client().unwrap(),
        slowdown: Arc::default(),
        retries: Default::default(),
        load: Arc::default(),
        refusals: Arc::default(),
        attempts: Arc::default(),
        requests: Arc::default(),
        alerts: Arc::default(),
        chatgpt: Arc::default(),
    };
    let held = match db.is_postgres() {
        true => db.hold_writes("accounts").await,
        false => db.hold_ledger().await,
    };

    let secret = "sk-new".to_string();
    let left = replace_secret(&state, id, secret.into(), "cli").now_or_never();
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

/// The new secret can be read as soon as its write commits, so the account is
/// marked as written before that: here while the write is still held.
#[tokio::test]
async fn an_account_counts_as_written_before_its_secret_is_stored() {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let master = MasterKey::generate();
    let check = store
        .keep_master_check(&master.seal(b"check"))
        .await
        .unwrap();
    let old = store.add_account("prov", "one", b"sealed").await.unwrap();
    let clock = Arc::new(SystemClock);
    let pool = Arc::new(Pool::new(store.clone(), clock.clone()));
    let toml = "[providers.prov]\nbase_url = \"https://example.test\"";
    let state = AppState {
        config: Arc::new(Config::parse(toml).unwrap()),
        arrival: Default::default(),
        store: store.clone(),
        master: Arc::new(crate::sealer::Sealer::new(master, false)),
        master_check: Some(check.into()),
        clock,
        pool: pool.clone(),
        http: crate::http_client().unwrap(),
        slowdown: Arc::default(),
        retries: Default::default(),
        load: Arc::default(),
        refusals: Arc::default(),
        attempts: Arc::default(),
        requests: Arc::default(),
        alerts: Arc::default(),
        chatgpt: Arc::default(),
    };
    let new = store.add_account("prov", "other", b"sealed").await.unwrap();
    let added = crate::store::Account {
        name: "two".to_string(),
        ..new
    };
    let arrived = pool.writes();
    assert!(!pool.written_after(&old, arrived));
    assert!(!pool.written_after(&added, arrived));
    let held = match db.is_postgres() {
        true => db.hold_writes("accounts").await,
        false => db.hold_ledger().await,
    };

    let replacing = tokio::spawn({
        let state = state.clone();
        async move { replace_secret(&state, old.id, "sk-new".to_string().into(), "cli").await }
    });
    let adding = tokio::spawn({
        let state = state.clone();
        let new = NewAccount {
            provider: "prov".into(),
            name: "two".into(),
            secret: "sk-two".to_string().into(),
        };
        async move { add_account(&state, new, "cli").await.map(drop) }
    });
    let marked = tokio::time::timeout(Duration::from_secs(4), async {
        while !(pool.written_after(&old, arrived) && pool.written_after(&added, arrived)) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    held.release().await;

    marked.expect("not marked while the write was held");
    assert!(replacing.await.unwrap().is_ok());
    assert!(adding.await.unwrap().is_ok());
}
