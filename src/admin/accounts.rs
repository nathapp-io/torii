//! Provider accounts: adding, ordering, resting and waking them.

use std::time::SystemTime;

use axum::extract::{Path, State};
use axum::response::Json;

use super::{AccountInfo, ApiError, Done, Input, NewAccount, NewOrder, check_name, id};
use crate::AppState;
use crate::pool::CoolingReason;
use crate::store::{Account, StoreError};

const NO_SUCH_ACCOUNT: &str = "no such account";
const UNKNOWN_PROVIDER: &str = "`provider` is not configured";
const BY_OPERATOR: &str = "disabled by operator";
const UNREADABLE: &str = "stored secret could not be opened";

pub(super) async fn add(
    State(state): State<AppState>,
    Input(new): Input<NewAccount>,
) -> Result<Json<AccountInfo>, ApiError> {
    if !state.config.providers.contains_key(&new.provider) {
        return Err(ApiError::not_found(UNKNOWN_PROVIDER));
    }
    check_name("name", &new.name)?;
    check_secret(&new.secret)?;
    let sealed = state.master.seal(new.secret.as_bytes());
    let account = state.store.add_account(&new.provider, &new.name, &sealed)?;
    Ok(Json(info(&state, account)?))
}

/// Visible ASCII, with spaces only inside, so it can be sent as a header value
/// unchanged. The message never quotes the secret.
fn check_secret(secret: &str) -> Result<(), ApiError> {
    if secret.is_empty() {
        return Err(ApiError::invalid("`secret` is empty"));
    }
    let visible = secret.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
    if !visible || secret.trim() != secret {
        return Err(ApiError::invalid(
            "`secret` is not usable as an HTTP header value: it has control or non-visible \
             characters, or a space at either end",
        ));
    }
    Ok(())
}

/// An account whose secret cannot be opened is `unreadable` whatever else it
/// is, so that a wrong master key never looks healthy.
pub(super) fn info(state: &AppState, account: Account) -> Result<AccountInfo, StoreError> {
    let (kind, until, reason) = if !state.secret_opens(account.id)? {
        ("unreadable", None, Some(UNREADABLE.to_string()))
    } else if !account.enabled {
        ("disabled", None, account.disabled_reason)
    } else if let Some(until) = state.pool.cooling_until(account.id) {
        let reason = state.pool.cooling_reason(account.id).map(reason_name);
        ("cooling", Some(rfc3339(until)), reason.map(String::from))
    } else {
        ("active", None, None)
    };
    Ok(AccountInfo {
        id: account.id,
        provider: account.provider,
        name: account.name,
        state: kind.to_string(),
        until,
        reason,
    })
}

fn reason_name(reason: CoolingReason) -> &'static str {
    match reason {
        CoolingReason::Quota => "quota",
        CoolingReason::Transient => "transient",
        CoolingReason::Rejected => "rejected",
    }
}

/// UTC, to the second.
fn rfc3339(time: SystemTime) -> String {
    humantime::format_rfc3339_seconds(time).to_string()
}

pub(super) async fn list(
    State(state): State<AppState>,
) -> Result<Json<Vec<AccountInfo>>, ApiError> {
    let accounts = state.store.list_accounts(None)?;
    let listed = accounts.into_iter().map(|account| info(&state, account));
    Ok(Json(listed.collect::<Result<_, _>>()?))
}

/// Also forgets the account's cooldown.
pub(super) async fn enable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    let id = id(path, NO_SUCH_ACCOUNT)?;
    if !state.store.set_account_enabled(id, true, None)? {
        return Err(ApiError::not_found(NO_SUCH_ACCOUNT));
    }
    state.pool.clear(id);
    Ok(Json(Done {}))
}

pub(super) async fn disable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    let id = id(path, NO_SUCH_ACCOUNT)?;
    if !state
        .store
        .set_account_enabled(id, false, Some(BY_OPERATOR))?
    {
        return Err(ApiError::not_found(NO_SUCH_ACCOUNT));
    }
    Ok(Json(Done {}))
}

pub(super) async fn order(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Input(new): Input<NewOrder>,
) -> Result<Json<Done>, ApiError> {
    if !state.config.providers.contains_key(&provider) {
        return Err(ApiError::not_found(UNKNOWN_PROVIDER));
    }
    state.store.set_account_order(&provider, &new.names)?;
    Ok(Json(Done {}))
}
