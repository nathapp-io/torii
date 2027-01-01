//! One request with an account's secret that costs nothing, to the path that
//! the config names for it. torii does not guess the path, as some providers
//! answer a list of models to whatever secret comes with it.

use std::time::Duration;

use axum::http::header::USER_AGENT;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use tokio::time::Instant;

use super::accounts::{NOT_FITTING, UNREADABLE};
use super::{ApiError, NO_SECRET};
use crate::AppState;
use crate::auth::{KeyHeader, apply_credential};
use crate::config::{AuthStyle, ProviderConfig, WireSetting};
use crate::pool::Taken;
use crate::proxy::fits;
use crate::proxy::forward::upstream_url;
use crate::store::Account;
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
/// No provider has given this out.
const MADE_UP: &[u8] = b"torii-made-up-key";

/// What came of the request, and what it was sent with.
pub(crate) struct Probed {
    /// `None` when there was no reply.
    pub status: Option<StatusCode>,
    pub latency: Duration,
    /// The header that the secret was sent in.
    pub sent_in: String,
    /// The account as it was before its secret was read.
    pub taken: Taken,
    /// The secret, as it is stored.
    pub sealed: Vec<u8>,
}

/// Changes nothing. `used` is the header for a provider that mirrors the
/// caller's; without it torii chooses one.
pub(crate) async fn probe(
    state: &AppState,
    provider: &ProviderConfig,
    account: &Account,
    used: Option<KeyHeader>,
) -> Result<Probed, ApiError> {
    if !fits(provider, account) {
        return Err(ApiError::conflict(NOT_FITTING));
    }
    if provider.auth == AuthStyle::ChatGpt {
        return Err(ApiError::invalid(SIGN_IN));
    }
    if provider.auth == AuthStyle::None {
        return Err(ApiError::invalid(NO_AUTH));
    }
    if provider.test_path.is_none() {
        return Err(ApiError::conflict(NOT_SET));
    }
    let taken = state.pool.taken(account.id);
    let sealed = state.store.account_secret(account.id).await?;
    if sealed.is_empty() {
        return Err(ApiError::conflict(NO_SECRET));
    }
    // As for a caller's request: a new secret never goes to an old address.
    if state.secret_is_for_elsewhere(provider, account) {
        return Err(ApiError::conflict(MOVED));
    }
    let secret = state.master.open(account, &sealed).ok();
    let secret = secret.ok_or_else(|| ApiError::conflict(UNREADABLE))?;
    let (headers, sent_in) =
        headers(provider, &secret, used).ok_or_else(|| ApiError::conflict(UNUSABLE))?;

    let sent = Instant::now();
    Ok(Probed {
        status: send(state, provider, headers).await,
        latency: sent.elapsed(),
        sent_in,
        taken,
        sealed,
    })
}

/// What a key that is none gets in the same header: it tells whether the
/// provider looks at that header at all.
pub(crate) async fn probe_made_up(
    state: &AppState,
    provider: &ProviderConfig,
    used: KeyHeader,
) -> Option<StatusCode> {
    let (headers, _) = headers(provider, MADE_UP, Some(used))?;
    send(state, provider, headers).await
}

/// What a request without any key gets.
pub(crate) async fn probe_without_key(
    state: &AppState,
    provider: &ProviderConfig,
) -> Option<StatusCode> {
    let mut headers = HeaderMap::new();
    if let Some(agent) = &provider.user_agent {
        headers.insert(USER_AGENT, agent.clone());
    }
    send(state, provider, headers).await
}

/// The status of the reply, if there was one.
async fn send(
    state: &AppState,
    provider: &ProviderConfig,
    headers: HeaderMap,
) -> Option<StatusCode> {
    let path = provider.test_path.as_deref()?;
    let request = state
        .http
        .get(upstream_url(&provider.base_url, path, None))
        .headers(headers);
    let within = WAIT.min(Duration::from_secs(provider.idle_timeout_secs));
    // The body is left unread, whatever its size.
    let reply = tokio::time::timeout(within, request.send()).await;
    Some(reply.ok()?.ok()?.status())
}

/// The headers to send, and the name of the one with the secret; `None` when
/// it cannot be sent.
fn headers(
    provider: &ProviderConfig,
    secret: &[u8],
    used: Option<KeyHeader>,
) -> Option<(HeaderMap, String)> {
    let anthropic = provider.wire == WireSetting::Fixed(Wire::AnthropicMessages);
    // `mirror` follows the caller's header, and here is no caller.
    let as_caller = match anthropic {
        true => KeyHeader::XApiKey,
        false => KeyHeader::Bearer,
    };
    let as_caller = used.unwrap_or(as_caller);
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
