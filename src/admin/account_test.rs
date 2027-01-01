//! Trying out an account's secret: one request that costs nothing, to the path
//! that the config names for it. torii does not guess the path, as some
//! providers answer a list of models to whatever secret comes with it.

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::header::USER_AGENT;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Json;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::accounts::{NO_SUCH_ACCOUNT, NOT_FITTING, UNKNOWN_PROVIDER, UNREADABLE};
use super::{ApiError, BY_CLI, NO_SECRET, id};
use crate::AppState;
use crate::auth::{KeyHeader, apply_credential};
use crate::config::{AuthStyle, ProviderConfig, WireSetting};
use crate::pool::Outcome;
use crate::proxy::fits;
use crate::proxy::forward::upstream_url;
use crate::store::log_unrecorded;
use crate::wire::Wire;

/// The longest wait for the status, less than the command waits. A provider
/// with a shorter `idle_timeout_secs` is given that.
const WAIT: Duration = Duration::from_secs(10);
const NOT_SET: &str = "the provider has no `test_path` in the config: set it to a path that needs a \
                       good key and costs nothing, such as v1/models";
const SIGN_IN: &str = "a ChatGPT sign-in cannot be tested; `torii account list` shows whether it \
                       has ended";
const NO_AUTH: &str =
    "no secret is sent to a provider with `auth` = \"none\", so there is nothing to test";
const MOVED: &str = "the config or the account was just changed; try again";
const UNUSABLE: &str = "the stored secret is not usable as a header value";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Works,
    Refused,
    OutOfQuota,
    Unexpected,
    NotReached,
}

impl Verdict {
    fn of(status: StatusCode) -> Verdict {
        match status.as_u16() {
            200..=299 => Verdict::Works,
            401 | 403 => Verdict::Refused,
            402 | 429 => Verdict::OutOfQuota,
            _ => Verdict::Unexpected,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Tested {
    /// `None` when there was no reply.
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub verdict: Verdict,
    /// The header that the secret was sent in.
    pub sent_in: String,
    /// Whether torii chose that header, as `auth` leaves it to the caller.
    pub mirrored: bool,
}

/// Also of a disabled account, which stays so. Only a good answer changes
/// anything: it ends the account's rest, as one to a caller does.
pub(super) async fn test(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Tested>, ApiError> {
    let id = id(path, NO_SUCH_ACCOUNT)?;
    let accounts = state.store.list_accounts(None).await?;
    let account = accounts.into_iter().find(|account| account.id == id);
    let account = account.ok_or_else(|| ApiError::not_found(NO_SUCH_ACCOUNT))?;
    let Some(provider) = state.config.providers.get(&account.provider) else {
        return Err(ApiError::not_found(UNKNOWN_PROVIDER));
    };
    if !fits(provider, &account) {
        return Err(ApiError::conflict(NOT_FITTING));
    }
    if provider.auth == AuthStyle::ChatGpt {
        return Err(ApiError::invalid(SIGN_IN));
    }
    if provider.auth == AuthStyle::None {
        return Err(ApiError::invalid(NO_AUTH));
    }
    let Some(test_path) = &provider.test_path else {
        return Err(ApiError::conflict(NOT_SET));
    };
    let taken = state.pool.taken(id);
    let sealed = state.store.account_secret(id).await?;
    if sealed.is_empty() {
        return Err(ApiError::conflict(NO_SECRET));
    }
    // As for a caller's request: a new secret never goes to an old address.
    if state.secret_is_for_elsewhere(provider, &account) {
        return Err(ApiError::conflict(MOVED));
    }
    let secret = state.master.open(&account, &sealed).ok();
    let secret = secret.ok_or_else(|| ApiError::conflict(UNREADABLE))?;
    let (headers, sent_in) =
        headers(provider, &secret).ok_or_else(|| ApiError::conflict(UNUSABLE))?;

    let request = state
        .http
        .get(upstream_url(&provider.base_url, test_path, None))
        .headers(headers);
    let within = WAIT.min(Duration::from_secs(provider.idle_timeout_secs));
    let sent = Instant::now();
    // The body is left unread, whatever its size.
    let reply = tokio::time::timeout(within, request.send()).await;
    let latency_ms = u64::try_from(sent.elapsed().as_millis()).unwrap_or(u64::MAX);
    let status = reply.ok().and_then(Result::ok).map(|reply| reply.status());
    let verdict = status.map_or(Verdict::NotReached, Verdict::of);
    if verdict == Verdict::Works
        && !state.superseded(provider)
        && let Err(error) = state.pool.report(taken, &Outcome::Ok)
    {
        log_unrecorded(&provider.id, &error);
    }
    let status = status.map(|status| status.as_u16());
    tracing::info!(account_id = id, by = BY_CLI, status, "account tested");
    Ok(Json(Tested {
        status,
        latency_ms,
        verdict,
        sent_in,
        mirrored: provider.auth == AuthStyle::Mirror,
    }))
}

/// The headers to send, and the name of the one with the secret; `None` when
/// it cannot be sent.
fn headers(provider: &ProviderConfig, secret: &[u8]) -> Option<(HeaderMap, String)> {
    let anthropic = provider.wire == WireSetting::Fixed(Wire::AnthropicMessages);
    // `mirror` follows the caller's header, and here is no caller.
    let as_caller = match anthropic {
        true => KeyHeader::XApiKey,
        false => KeyHeader::Bearer,
    };
    let mut headers = HeaderMap::new();
    let secret = std::str::from_utf8(secret).ok()?;
    apply_credential(&mut headers, &provider.auth, as_caller, secret).ok()?;
    let sent_in = headers.keys().next()?.to_string();
    if sent_in == "x-api-key" {
        // That API answers nothing without it; others do not know it.
        let version = HeaderValue::from_static("2023-06-01");
        headers.insert("anthropic-version", version);
    }
    if let Some(agent) = &provider.user_agent {
        headers.insert(USER_AGENT, agent.clone());
    }
    Some((headers, sent_in))
}
