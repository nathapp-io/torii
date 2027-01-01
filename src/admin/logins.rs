//! Signing in with a ChatGPT account. With a code, one route starts a sign-in
//! and another asks the issuer once. With a browser, one gives the address to
//! open and another takes what the browser came back with. A code goes to the
//! operator in a reply and nowhere else.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Json;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{ApiError, BY_CLI, Input, check_name, finished};
use crate::AppState;
use crate::chatgpt::browser::Browser;
use crate::chatgpt::issuer::{Authorized, Issuer, IssuerError, Poll};
use crate::chatgpt::logins::{Finish, Found, Login, Way};
use crate::config::AuthStyle;
use crate::sealer::Owner;
use crate::store::{AccountKind, StoreError};

const UNKNOWN_PROVIDER: &str = "`provider` is not configured";
const NO_SUCH_LOGIN: &str = "no such sign-in";
const NOT_CHATGPT: &str =
    "the provider does not use `auth = \"chatgpt\"`; use `torii account add` for it";
const RUN_OUT: &str = "the code has run out; start the sign-in again";
const UNDER_WAY: &str = "a poll is already under way";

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
#[serde(deny_unknown_fields)]
pub struct NewBrowserLogin {
    pub provider: String,
    pub name: String,
    /// Where the operator's machine waits for the browser.
    pub port: u16,
}

/// Deliberately not `Debug`: the state is what tells the issuer's answer apart.
#[derive(Serialize, Deserialize)]
pub struct StartedBrowserLogin {
    pub id: String,
    pub url: String,
    pub state: String,
}

/// What the browser came back with. Deliberately not `Debug`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserBack {
    pub code: String,
    pub state: String,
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

/// Refuses a sign-in that could not be stored under this provider and name.
async fn check(state: &AppState, provider: &str, name: &str) -> Result<(), ApiError> {
    let Some(configured) = state.config.providers.get(provider) else {
        return Err(ApiError::not_found(UNKNOWN_PROVIDER));
    };
    check_name("name", name)?;
    if configured.auth != AuthStyle::ChatGpt {
        return Err(ApiError::new(StatusCode::CONFLICT, NOT_CHATGPT));
    }
    let accounts = state.store.list_accounts(Some(provider)).await?;
    if accounts
        .iter()
        .any(|a| a.name == name && a.kind == AccountKind::ApiKey)
    {
        return Err(ApiError::from(StoreError::DuplicateAccount));
    }
    Ok(())
}

/// Keeps the sign-in with the issuer and client id in use now.
async fn keep(state: &AppState, provider: &str, name: &str, way: Way) -> String {
    let chatgpt = &state.config.chatgpt;
    let logins = &state.chatgpt.logins;
    let _turn = logins.lock(provider, name).await;
    let issuer = (&chatgpt.issuer, chatgpt.client_id.as_str());
    logins.add(provider, name, way, issuer, state.clock.now())
}

pub(super) async fn start(
    State(state): State<AppState>,
    Input(new): Input<NewLogin>,
) -> Result<Json<StartedLogin>, ApiError> {
    check(&state, &new.provider, &new.name).await?;
    let issuer = Issuer {
        http: &state.http,
        base: &state.config.chatgpt.issuer,
        client_id: &state.config.chatgpt.client_id,
    };
    let code = issuer.start().await.map_err(issuer_refused)?;
    let (url, user_code) = (code.verification_url.clone(), code.user_code.clone());
    let interval = code.interval;
    let id = keep(&state, &new.provider, &new.name, Way::Code(code)).await;
    Ok(Json(StartedLogin {
        id,
        url,
        user_code,
        interval_secs: seconds(interval),
    }))
}

pub(super) async fn start_browser(
    State(state): State<AppState>,
    Input(new): Input<NewBrowserLogin>,
) -> Result<Json<StartedBrowserLogin>, ApiError> {
    check(&state, &new.provider, &new.name).await?;
    let browser = Browser::new(new.port);
    let chatgpt = &state.config.chatgpt;
    let url = browser.url(&chatgpt.issuer, &chatgpt.client_id);
    let expected = browser.state.clone();
    let id = keep(&state, &new.provider, &new.name, Way::Browser(browser)).await;
    Ok(Json(StartedBrowserLogin {
        id,
        url,
        state: expected,
    }))
}

fn find(state: &AppState, id: &str) -> Result<Arc<Login>, ApiError> {
    match state.chatgpt.logins.find(id, state.clock.now()) {
        Found::Open(login) => Ok(login),
        Found::RunOut => Err(ApiError::new(StatusCode::GONE, RUN_OUT)),
        Found::Unknown => Err(ApiError::not_found(NO_SUCH_LOGIN)),
    }
}

pub(super) async fn finish_browser(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Input(back): Input<BrowserBack>,
) -> Result<Json<PolledLogin>, ApiError> {
    let login = find(&state, &id)?;
    let Way::Browser(browser) = &login.way else {
        return Err(ApiError::not_found(NO_SUCH_LOGIN));
    };
    if back.state != browser.state {
        return Err(ApiError::invalid("`state` is not the sign-in's"));
    }
    let Some(_turn) = login.begin_poll() else {
        return Err(ApiError::new(StatusCode::CONFLICT, UNDER_WAY));
    };
    let authorized = Authorized {
        authorization_code: back.code,
        code_verifier: browser.verifier.clone(),
        redirect_uri: browser.redirect_uri.clone(),
    };
    trade(&state, &login, authorized).await
}

pub(super) async fn poll(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PolledLogin>, ApiError> {
    let login = find(&state, &id)?;
    let Way::Code(code) = &login.way else {
        return Err(ApiError::not_found(NO_SUCH_LOGIN));
    };
    // One poll at a time, so that two never use the same code.
    let Some(_turn) = login.begin_poll() else {
        return Err(ApiError::new(StatusCode::CONFLICT, UNDER_WAY));
    };
    let issuer = issuer_of(&state, &login);
    let interval = *login
        .interval
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let authorized = match issuer.poll(code, interval).await {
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
    trade(&state, &login, authorized).await
}

/// The issuer and client id that started it, whatever a reload changed.
fn issuer_of<'a>(state: &'a AppState, login: &'a Login) -> Issuer<'a> {
    Issuer {
        http: &state.http,
        base: &login.issuer,
        client_id: &login.client_id,
    }
}

/// Trades the authorization for tokens and stores them.
async fn trade(
    state: &AppState,
    login: &Login,
    authorized: Authorized,
) -> Result<Json<PolledLogin>, ApiError> {
    let issuer = issuer_of(state, login);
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
    let finish = state.chatgpt.logins.finish(&login.id, state.clock.now());
    let tokens = exchanged.map_err(issuer_refused)?;
    match finish {
        Finish::Current => {}
        Finish::RunOut => return Err(ApiError::new(StatusCode::GONE, RUN_OUT)),
        Finish::Replaced => return Err(ApiError::not_found(NO_SUCH_LOGIN)),
    }
    let account_id =
        store_tokens(state, &login.provider, &login.name, tokens.to_json(), turn).await?;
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
    tokens: Zeroizing<Vec<u8>>,
    turn: tokio::sync::OwnedMutexGuard<()>,
) -> Result<i64, ApiError> {
    let state = state.clone();
    let (provider, name) = (provider.to_string(), name.to_string());
    finished(async move {
        // Held until the write has committed, even if the poll is dropped.
        let _turn = turn;
        let owner = Owner {
            kind: AccountKind::ChatGpt,
            provider: &provider,
            name: &name,
        };
        let sealed = state.master.seal(owner, &tokens);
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
