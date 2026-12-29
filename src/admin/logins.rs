//! Signing in with a ChatGPT account: one route starts a sign-in, another asks
//! the issuer once. The code goes to the operator in a reply and nowhere else.

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::{ApiError, BY_CLI, Input, check_name, finished};
use crate::AppState;
use crate::chatgpt::issuer::{Issuer, IssuerError, Poll};
use crate::chatgpt::logins::{Finish, Found};
use crate::config::AuthStyle;
use crate::store::{AccountKind, StoreError};

const UNKNOWN_PROVIDER: &str = "`provider` is not configured";
const NO_SUCH_LOGIN: &str = "no such sign-in";
const NO_CLIENT_ID: &str = "`chatgpt.client_id` is not set in config.toml; set it and run \
                            `torii reload` before signing in";
const NOT_CHATGPT: &str =
    "the provider does not use `auth = \"chatgpt\"`; use `torii account add` for it";
const RUN_OUT: &str = "the code has run out; start the sign-in again";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewLogin {
    pub provider: String,
    pub name: String,
}

/// Deliberately not `Debug`: it holds a code.
#[derive(Serialize, Deserialize)]
pub struct StartedLogin {
    pub id: String,
    pub url: String,
    pub user_code: String,
    pub interval_secs: u64,
}

#[derive(Serialize, Deserialize)]
pub struct PolledLogin {
    /// `pending` or `done`.
    pub state: String,
    #[serde(default)]
    pub interval_secs: Option<u64>,
    #[serde(default)]
    pub account_id: Option<i64>,
}

/// An interval of 0 is taken as a second.
fn seconds(interval: Duration) -> u64 {
    interval.as_secs().max(1)
}

fn issuer_refused(error: IssuerError) -> ApiError {
    // The error says the step and the status, never text from the reply.
    ApiError::new(StatusCode::BAD_GATEWAY, error.to_string())
}

pub(super) async fn start(
    State(state): State<AppState>,
    Input(new): Input<NewLogin>,
) -> Result<Json<StartedLogin>, ApiError> {
    let Some(provider) = state.config.providers.get(&new.provider) else {
        return Err(ApiError::not_found(UNKNOWN_PROVIDER));
    };
    check_name("name", &new.name)?;
    if provider.auth != AuthStyle::ChatGpt {
        return Err(ApiError::new(StatusCode::CONFLICT, NOT_CHATGPT));
    }
    let Some(client_id) = state.config.chatgpt.client_id.as_deref() else {
        return Err(ApiError::new(StatusCode::CONFLICT, NO_CLIENT_ID));
    };
    let accounts = state.store.list_accounts(Some(&new.provider)).await?;
    if accounts
        .iter()
        .any(|a| a.name == new.name && a.kind == AccountKind::ApiKey)
    {
        return Err(ApiError::from(StoreError::DuplicateAccount));
    }
    let issuer = Issuer {
        http: &state.http,
        base: &state.config.chatgpt.issuer,
        client_id,
    };
    let code = issuer.start().await.map_err(issuer_refused)?;
    let (url, user_code) = (code.verification_url.clone(), code.user_code.clone());
    let _turn = state.chatgpt.logins.lock(&new.provider, &new.name).await;
    let (id, interval) = state.chatgpt.logins.add(
        &new.provider,
        &new.name,
        code,
        (&state.config.chatgpt.issuer, client_id),
        state.clock.now(),
    );
    Ok(Json(StartedLogin {
        id,
        url,
        user_code,
        interval_secs: seconds(interval),
    }))
}

pub(super) async fn poll(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PolledLogin>, ApiError> {
    let login = match state.chatgpt.logins.find(&id, state.clock.now()) {
        Found::Open(login) => login,
        Found::RunOut => return Err(ApiError::new(StatusCode::GONE, RUN_OUT)),
        Found::Unknown => return Err(ApiError::not_found(NO_SUCH_LOGIN)),
    };
    // One poll at a time, so that two never use the same code.
    let Some(_turn) = login.begin_poll() else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a poll is already under way",
        ));
    };
    // The issuer and client id that started it, whatever a reload changed.
    let issuer = Issuer {
        http: &state.http,
        base: &login.issuer,
        client_id: &login.client_id,
    };
    let interval = *login
        .interval
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let authorized = match issuer.poll(&login.code, interval).await {
        Ok(Poll::Pending(next)) => {
            *login
                .interval
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
            return Ok(Json(PolledLogin {
                state: "pending".into(),
                interval_secs: Some(seconds(next)),
                account_id: None,
            }));
        }
        Ok(Poll::Ready(authorized)) => authorized,
        Err(error) => {
            state.chatgpt.logins.end(&id);
            return Err(issuer_refused(error));
        }
    };
    // The code is used up whatever follows, so the sign-in ends on a failure.
    let exchanged = issuer.exchange(&authorized, &*state.clock).await;
    // Finishing decides, under the lock of the name that a newer sign-in needs
    // to be installed: one that replaced this meanwhile stays, and so does the
    // deadline. The lock is held through the committed write.
    let turn = state
        .chatgpt
        .logins
        .lock(&login.provider, &login.name)
        .await;
    let finish = state.chatgpt.logins.finish(&id, state.clock.now());
    let tokens = exchanged.map_err(issuer_refused)?;
    match finish {
        Finish::Current => {}
        Finish::RunOut => return Err(ApiError::new(StatusCode::GONE, RUN_OUT)),
        Finish::Replaced => return Err(ApiError::not_found(NO_SUCH_LOGIN)),
    }
    let account_id =
        store_tokens(&state, &login.provider, &login.name, tokens.to_json(), turn).await?;
    Ok(Json(PolledLogin {
        state: "done".into(),
        interval_secs: None,
        account_id: Some(account_id),
    }))
}

/// As `add_account` does, and for an account that exists as `replace_secret`
/// does: the pool is told before the write, and an old account's cooldown is
/// forgotten after it.
async fn store_tokens(
    state: &AppState,
    provider: &str,
    name: &str,
    tokens: Vec<u8>,
    turn: tokio::sync::OwnedMutexGuard<()>,
) -> Result<i64, ApiError> {
    let state = state.clone();
    let (provider, name) = (provider.to_string(), name.to_string());
    finished(async move {
        // Held until the write has committed, even if the poll is dropped.
        let _turn = turn;
        let sealed = state.master.seal(&tokens);
        let existing = state
            .store
            .list_accounts(Some(&provider))
            .await?
            .into_iter()
            .find(|account| account.name == name);
        state.pool.note_added(&provider, &name);
        if let Some(account) = &existing {
            state.pool.note_replaced(account.id);
        }
        let account = state
            .store
            .sign_in_account(&provider, &name, &sealed, state.master_check.as_deref())
            .await?;
        if existing.is_some() {
            state.pool.clear(account.id);
        }
        tracing::info!(account_id = account.id, by = BY_CLI, "signed in");
        Ok(account.id)
    })
    .await
}
