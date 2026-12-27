use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use futures_util::FutureExt;

use super::enable;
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
    pool.report(id, &quota).unwrap();
    let state = AppState {
        config: Arc::new(Config::parse("").unwrap()),
        store: store.clone(),
        master: Arc::new(MasterKey::generate()),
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
