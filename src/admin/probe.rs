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
/// The longest reply that is read.
const FETCH_MAX: usize = 64 * 1024;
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
    let (headers, sent_in, taken, sealed) = with_secret(state, provider, account, used).await?;
    let sent = Instant::now();
    Ok(Probed {
        status: send(state, provider, headers).await,
        latency: sent.elapsed(),
        sent_in,
        taken,
        sealed,
    })
}

/// The headers of a request with the account's secret, as `headers` gives them,
/// and the account and the stored secret as they were.
async fn with_secret(
    state: &AppState,
    provider: &ProviderConfig,
    account: &Account,
    used: Option<KeyHeader>,
) -> Result<(HeaderMap, String, Taken, Vec<u8>), ApiError> {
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
    Ok((headers, sent_in, taken, sealed))
}

/// Why there is no answer to read, for the log.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum NoAnswer {
    /// The secret could not be sent.
    NotSent,
    NoReply,
    Status(u16),
    TooLong,
}

/// The whole body of a good reply from `path`, asked for with the account's
/// secret, and the account as it was before that was read.
pub(crate) async fn fetch(
    state: &AppState,
    provider: &ProviderConfig,
    account: &Account,
    path: &str,
) -> Result<(Vec<u8>, Taken), NoAnswer> {
    if !fits(provider, account) {
        return Err(NoAnswer::NotSent);
    }
    let sendable = with_secret(state, provider, account, None).await;
    let (headers, _, taken, _) = sendable.map_err(|_| NoAnswer::NotSent)?;
    let request = state
        .http
        .get(upstream_url(&provider.base_url, path, None))
        .headers(headers);
    let read = async {
        let mut reply = request.send().await.map_err(|_| NoAnswer::NoReply)?;
        if reply.status() != StatusCode::OK {
            return Err(NoAnswer::Status(reply.status().as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(|_| NoAnswer::NoReply)? {
            if body.len() + chunk.len() > FETCH_MAX {
                return Err(NoAnswer::TooLong);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    };
    let body = tokio::time::timeout(WAIT, read).await;
    Ok((body.map_err(|_| NoAnswer::NoReply)??, taken))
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
