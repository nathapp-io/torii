use std::sync::Arc;

use super::*;
use crate::auth::KeyHeader;
use crate::clock::{Clock, SystemClock};
use crate::config::Config;
use crate::pool::Pool;
use crate::sealer::{Owner, Sealer};
use crate::secret::MasterKey;
use crate::store::AccountKind;
use crate::testdb::TestDb;

async fn setup() -> (TestDb, AppState, Account, Vec<u8>) {
    let db = TestDb::temporary().await;
    let store = db.store().await;
    let clock = Arc::new(SystemClock);
    let config =
        Config::parse("[providers.codex]\nbase_url = 'http://127.0.0.1:1'\nauth = 'chatgpt'")
            .unwrap();
    let master = Arc::new(Sealer::new(MasterKey::generate(), true));
    let owner = Owner {
        kind: AccountKind::ChatGpt,
        provider: "codex",
        name: "one",
    };
    let now = seconds(clock.now());
    let tokens = ChatGptTokens {
        access_token: "replacement".into(),
        refresh_token: "refresh".into(),
        account_id: "account".into(),
        expires_at: now + 3600,
        obtained_at: now,
    };
    let sealed = master.seal(owner, &tokens.to_json());
    let account = store
        .sign_in_account("codex", "one", &sealed, None)
        .await
        .unwrap();
    let state = AppState {
        config: Arc::new(config),
        arrival: Default::default(),
        pool: Arc::new(Pool::new(store.clone(), clock.clone())),
        store,
        master,
        master_check: None,
        clock,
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
    (db, state, account, sealed)
}

#[tokio::test]
async fn a_locally_refused_replacement_cannot_supply_retry_headers_without_a_shared_marker() {
    let (_db, state, account, sealed) = setup().await;
    // Multiple refusals must not overwrite one another in process memory.
    state.chatgpt.refreshes.note_ended(account.id, &sealed);
    state
        .chatgpt
        .refreshes
        .note_ended(account.id, b"another secret");
    let provider = &state.config.providers["codex"];
    let outbound = Outbound {
        provider,
        used: KeyHeader::Bearer,
        method: axum::http::Method::POST,
        url: provider.base_url.clone(),
        headers: HeaderMap::new(),
        may_bill: true,
        session: None,
    };
    let call = Call {
        state: &state,
        outbound: &outbound,
        account: &account,
        idle: Duration::from_secs(1),
    };
    // No persisted marker: these checks must consult the local exact secret.
    assert!(
        !state
            .store
            .account_state(account.id)
            .await
            .unwrap()
            .unwrap()
            .2
    );
    assert!(matches!(ready(&call, b"old secret").await, Ok(Ready::Next)));
    assert!(matches!(
        with(&call, &sealed, state.pool.taken(account.id)),
        Ready::Stand
    ));
    assert!(matches!(
        refresh::tokens_for(
            &state,
            provider,
            &account,
            sealed,
            state.pool.taken(account.id)
        )
        .await
        .unwrap(),
        refresh::Pick::Next
    ));
}

#[tokio::test]
async fn fresh_tokens_are_checked_against_the_exact_current_secret() {
    let (_db, state, account, current) = setup().await;
    let mut old =
        ChatGptTokens::from_json(&state.master.open(&account, &current).unwrap()).unwrap();
    old.access_token = "stale".into();
    let stale = state.master.seal(&account, &old.to_json());
    let provider = &state.config.providers["codex"];
    let pick = refresh::tokens_for(
        &state,
        provider,
        &account,
        stale,
        state.pool.taken(account.id),
    )
    .await
    .unwrap();
    let refresh::Pick::Use(tokens, sealed, _) = pick else {
        panic!("replacement was not selected")
    };
    assert_eq!(tokens.access_token, "replacement");
    assert_eq!(sealed, current);
}
