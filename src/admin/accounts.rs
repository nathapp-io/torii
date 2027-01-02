//! Provider accounts: adding, ordering, resting and waking them.

use std::time::SystemTime;

use axum::extract::{Path, State};
use axum::response::Json;
use zeroize::Zeroizing;

use super::{
    AccountInfo, ApiError, BY_CLI, Done, Input, NewAccount, NewOrder, NewSecret, check_name,
    finished, id,
};
use crate::AppState;
use crate::calendar;
use crate::config::{AuthStyle, ProviderConfig};
use crate::pool::CoolingReason;
use crate::proxy::fits;
use crate::sealer::Owner;
use crate::store::{Account, AccountKind, StoreError};

pub(super) const NO_SUCH_ACCOUNT: &str = "no such account";
pub(super) const UNKNOWN_PROVIDER: &str = "`provider` is not configured";
const BY_OPERATOR: &str = "disabled by operator";
pub(super) const UNREADABLE: &str = "stored secret could not be opened";
pub(super) const NOT_FITTING: &str = "the provider's `auth` does not fit this account";
const STUCK: &str = "a refresh of the sign-in did not finish or was refused; run `torii account \
                     login` to sign in again";
pub(crate) const NO_SECRET: &str = "the account has no secret";
const SIGNED_IN: &str = "a ChatGPT account is signed in with `torii account login`";
const SIGNED_IN_AGAIN: &str =
    "a ChatGPT account is given a new sign-in with `torii account login`, not a new secret";

pub(super) async fn add(
    State(state): State<AppState>,
    Input(new): Input<NewAccount>,
) -> Result<Json<AccountInfo>, ApiError> {
    add_account(&state, new, BY_CLI).await.map(Json)
}

pub(crate) async fn add_account(
    state: &AppState,
    new: NewAccount,
    by: &'static str,
) -> Result<AccountInfo, ApiError> {
    let Some(provider) = state.config.providers.get(&new.provider) else {
        return Err(ApiError::not_found(UNKNOWN_PROVIDER));
    };
    if provider.auth == AuthStyle::ChatGpt {
        return Err(ApiError::invalid(SIGNED_IN));
    }
    check_name("name", &new.name)?;
    check_secret(&new.secret)?;
    let state = state.clone();
    finished(async move {
        let owner = Owner {
            kind: AccountKind::ApiKey,
            provider: &new.provider,
            name: &new.name,
        };
        let sealed = state.master.seal(owner, new.secret.as_bytes());
        state.pool.note_added(&new.provider, &new.name);
        let account = state
            .store
            .add_account_under_known_key(
                &new.provider,
                &new.name,
                &sealed,
                state.master_check.as_deref(),
            )
            .await?;
        tracing::info!(account_id = account.id, by, "account added");
        Ok(info(&state, account).await?)
    })
    .await
}

pub(super) async fn replace(
    State(state): State<AppState>,
    path: Path<String>,
    Input(new): Input<NewSecret>,
) -> Result<Json<Done>, ApiError> {
    replace_secret(&state, id(path, NO_SUCH_ACCOUNT)?, new.secret, BY_CLI).await?;
    Ok(Json(Done {}))
}

/// The account is enabled afterwards and its cooldown forgotten: what was held
/// against it was about the old secret.
pub(crate) async fn replace_secret(
    state: &AppState,
    id: i64,
    secret: Zeroizing<String>,
    by: &'static str,
) -> Result<(), ApiError> {
    check_secret(&secret)?;
    let state = state.clone();
    finished(async move {
        let accounts = state.store.list_accounts(None).await?;
        let account = accounts.into_iter().find(|account| account.id == id);
        let account = account.ok_or(StoreError::NoSuchAccount)?;
        let sealed = state.master.seal(&account, secret.as_bytes());
        let check = state.master_check.as_deref();
        state.pool.note_replaced(id);
        state
            .store
            .replace_account_secret(id, &sealed, check)
            .await
            .map_err(|error| match error {
                StoreError::ChatGptAccount => ApiError::invalid(SIGNED_IN_AGAIN),
                other => ApiError::from(other),
            })?;
        state.pool.clear(id);
        tracing::info!(account_id = id, by, "account secret replaced");
        Ok(())
    })
    .await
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
/// is, so that a wrong master key never looks healthy. One without a secret is
/// `disabled`: there is nothing to open, and no request can use it.
pub(super) async fn info(state: &AppState, account: Account) -> Result<AccountInfo, StoreError> {
    let opens = state.secret_opens(&account).await?;
    // Not what was said of an account whose provider has since changed.
    let provider = state.config.providers.get(&account.provider);
    let source = provider.map(ProviderConfig::quota_source);
    let full = source.and_then(|source| state.pool.full(account.id, source));
    let (kind, until, reason) = if opens.is_none() {
        let reason = account.disabled_reason.unwrap_or_else(|| NO_SECRET.into());
        ("disabled", None, Some(reason))
    } else if state
        .config
        .providers
        .get(&account.provider)
        .is_some_and(|provider| !fits(provider, &account))
    {
        ("disabled", None, Some(NOT_FITTING.to_string()))
    } else if opens == Some(false) {
        ("unreadable", None, Some(UNREADABLE.to_string()))
    } else if !account.enabled {
        ("disabled", None, account.disabled_reason)
    } else if is_stuck(state, &account).await? {
        ("stuck", None, Some(STUCK.to_string()))
    } else if let Some(until) = state.pool.cooling_until(account.id) {
        let reason = state.pool.cooling_reason(account.id).map(reason_name);
        ("cooling", Some(rfc3339(until)), reason.map(String::from))
    } else if let Some(full) = full {
        // Tried after all others until then; see `Pool::candidates`.
        let reason = format!("{} limit", full.limit);
        ("full", full.resets.map(rfc3339), Some(reason))
    } else {
        ("active", None, None)
    };
    let quota = source.map(|source| state.pool.quota(account.id, source));
    Ok(AccountInfo {
        id: account.id,
        provider: account.provider,
        name: account.name,
        state: kind.to_string(),
        until,
        reason,
        quota: quota.into_iter().flatten().map(Into::into).collect(),
        enabled: account.enabled,
        kind: account.kind,
    })
}

/// Whether a ChatGPT sign-in cannot be used, as a refresh of it has neither
/// ended nor is under way here. One in another instance looks the same for the
/// moment that it takes.
async fn is_stuck(state: &AppState, account: &Account) -> Result<bool, StoreError> {
    let refreshes = &state.chatgpt.refreshes;
    // Asked on both sides of the read, as one may end or begin meanwhile.
    if account.kind != AccountKind::ChatGpt || refreshes.is_running(account.id) {
        return Ok(false);
    }
    let found = state.store.account_state(account.id).await?;
    let fenced = found.is_some_and(|(_, _, fenced)| fenced);
    Ok(fenced && !refreshes.is_running(account.id))
}

fn reason_name(reason: CoolingReason) -> &'static str {
    match reason {
        CoolingReason::Quota => "quota",
        CoolingReason::Transient => "transient",
        CoolingReason::Rejected => "rejected",
        CoolingReason::KeyRefused => "key_refused",
    }
}

/// UTC, to the second.
fn rfc3339(time: SystemTime) -> String {
    calendar::rfc3339(time)
}

pub(super) async fn list(
    State(state): State<AppState>,
) -> Result<Json<Vec<AccountInfo>>, ApiError> {
    accounts(&state).await.map(Json)
}

/// The accounts, by provider and then in the order they are used.
pub(crate) async fn accounts(state: &AppState) -> Result<Vec<AccountInfo>, ApiError> {
    let mut listed = Vec::new();
    for account in state.store.list_accounts(None).await? {
        listed.push(info(state, account).await?);
    }
    Ok(listed)
}

pub(super) async fn enable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    enable_account(&state, id(path, NO_SUCH_ACCOUNT)?, BY_CLI).await?;
    Ok(Json(Done {}))
}

/// Also forgets the account's cooldown.
pub(crate) async fn enable_account(
    state: &AppState,
    id: i64,
    by: &'static str,
) -> Result<(), ApiError> {
    let (store, pool) = (state.store.clone(), state.pool.clone());
    // Also so that the account is not left enabled and still resting.
    finished(async move {
        if !store.set_account_enabled(id, true, None).await? {
            return Err(ApiError::not_found(NO_SUCH_ACCOUNT));
        }
        pool.clear(id);
        tracing::info!(account_id = id, by, "account enabled");
        Ok(())
    })
    .await
}

pub(super) async fn disable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    disable_account(&state, id(path, NO_SUCH_ACCOUNT)?, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(crate) async fn disable_account(
    state: &AppState,
    id: i64,
    by: &'static str,
) -> Result<(), ApiError> {
    let store = state.store.clone();
    finished(async move {
        let found = store.set_account_enabled(id, false, Some(BY_OPERATOR));
        if !found.await? {
            return Err(ApiError::not_found(NO_SUCH_ACCOUNT));
        }
        tracing::info!(account_id = id, by, "account disabled");
        Ok(())
    })
    .await
}

pub(super) async fn delete(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    delete_account(&state, id(path, NO_SUCH_ACCOUNT)?, BY_CLI).await?;
    Ok(Json(Done {}))
}

/// Deletes the account for good, whether or not its provider is still in the
/// config. An account already deleted is `no such account`.
pub(crate) async fn delete_account(
    state: &AppState,
    id: i64,
    by: &'static str,
) -> Result<(), ApiError> {
    let store = state.store.clone();
    finished(async move {
        store.delete_account(id).await?;
        tracing::info!(account_id = id, by, "account deleted");
        Ok(())
    })
    .await
}

pub(super) async fn order(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Input(new): Input<NewOrder>,
) -> Result<Json<Done>, ApiError> {
    order_accounts(&state, &provider, &new.names, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(crate) async fn order_accounts(
    state: &AppState,
    provider: &str,
    names: &[String],
    by: &'static str,
) -> Result<(), ApiError> {
    if !state.config.providers.contains_key(provider) {
        return Err(ApiError::not_found(UNKNOWN_PROVIDER));
    }
    let store = state.store.clone();
    let (provider, names) = (provider.to_string(), names.to_vec());
    finished(async move {
        store.set_account_order(&provider, &names).await?;
        tracing::info!(provider = provider.as_str(), by, "account order set");
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests;
