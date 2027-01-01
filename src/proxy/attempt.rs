//! Sending a request to one account after another until one of them answers.

use std::time::Duration;

use axum::http::Method;
use axum::http::header::{self, HeaderMap, HeaderValue};
use reqwest::RequestBuilder;
use url::Url;

use super::Refusal;
use super::body::{RequestBody, Streamed, unreadable};
use super::forward::filter_request_headers;
use super::stream::IdleTimeout;
use super::unauthorized::{self, Call, Retry};
use crate::AppState;
use crate::attempts::{Attempt, Came};
use crate::auth::{CHATGPT_ACCOUNT_ID, KeyHeader, apply_chatgpt, apply_credential};
use crate::chatgpt::refresh;
use crate::config::{AuthStyle, ProviderConfig};
use crate::pool::{Outcome, SessionKey, Taken, classify_at};
use crate::store::{Account, AccountKind, StoreError, log_unrecorded};
use crate::wire::GatewayErrorKind;

const UNUSABLE_TOKENS: &str = "stored sign-in is not usable";

const UNUSABLE_SECRET: &str = "stored secret is not usable as a header value";
const UNOPENED_SECRET: &str = "stored secret could not be opened";

/// What is the same for every account a request is tried on.
pub(super) struct Outbound<'a> {
    pub provider: &'a ProviderConfig,
    /// The header the caller's key arrived in.
    pub used: KeyHeader,
    pub method: Method,
    pub url: Url,
    /// Without any credential.
    pub headers: HeaderMap,
    /// The caller's conversation, if it named one.
    pub session: Option<SessionKey>,
}

/// The caller's headers, made ready for the provider.
pub(super) fn forwarded_headers(provider: &ProviderConfig, mut headers: HeaderMap) -> HeaderMap {
    // A caller must never be able to supply the credential header itself.
    if let AuthStyle::Header(name) = &provider.auth {
        headers.remove(name.as_str());
    }
    // The account's own id is set later.
    if provider.auth == AuthStyle::ChatGpt {
        headers.remove(CHATGPT_ACCOUNT_ID);
    }
    filter_request_headers(&mut headers);
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    headers
}

/// Puts the provider's configured `user-agent`, if any, in place of the
/// caller's. Done after the caller's headers are checked for gateway keys.
pub(super) fn with_user_agent(provider: &ProviderConfig, mut headers: HeaderMap) -> HeaderMap {
    if let Some(agent) = &provider.user_agent {
        headers.insert(header::USER_AGENT, agent.clone());
    }
    headers
}

/// The headers with the account's credential added, or none when the account
/// cannot be used. A secret that opens but cannot be sent disables the account.
/// One that does not open may mean the master key is wrong, which says nothing
/// about the account, so nothing is stored.
async fn credentialed(
    state: &AppState,
    outbound: &Outbound<'_>,
    account: &Account,
    taken: Taken,
    rested: &mut bool,
) -> Result<Option<(HeaderMap, Option<Vec<u8>>, Taken)>, Refusal> {
    let sealed = state.store.account_secret(account.id).await?;
    // No secret, which the listing says; not worth a line for every request.
    if sealed.is_empty() {
        return Ok(None);
    }
    // Skipped, not disabled: the config may change back. Before the secret is
    // opened, so tokens are never sent as an API key, nor a key as tokens.
    if !fits(outbound.provider, account) {
        return Ok(None);
    }
    // Skipped as if it were not there. Asked after the read: an account is
    // marked before its secret is written, so a new one is not missed.
    if state.secret_is_for_elsewhere(outbound.provider, account) {
        return Ok(None);
    }
    let mut headers = outbound.headers.clone();
    if outbound.provider.auth == AuthStyle::ChatGpt {
        // Refreshed first when they are near their end.
        let (tokens, used, taken) =
            match refresh::tokens_for(state, outbound.provider, account, sealed, taken).await? {
                refresh::Pick::Use(tokens, used, taken) => (tokens, used, taken),
                refresh::Pick::Next => return Ok(None),
                refresh::Pick::Rest => {
                    report(state, outbound, taken, &Outcome::Transient);
                    *rested = true;
                    return Ok(None);
                }
            };
        if state.chatgpt.refreshes.locally_ended(account.id, &used) {
            return Ok(None);
        }
        if apply_chatgpt(&mut headers, &tokens.access_token, &tokens.account_id).is_ok() {
            return Ok(Some((headers, Some(used), taken)));
        }
        // Not disabled: a new sign-in may renew what is stored.
        tracing::error!(
            account_id = account.id,
            reason = UNUSABLE_TOKENS,
            "skipping the account"
        );
        return Ok(None);
    }
    let Ok(secret) = state.master.open(account, &sealed) else {
        tracing::error!(
            account_id = account.id,
            reason = UNOPENED_SECRET,
            "skipping the account"
        );
        return Ok(None);
    };
    let applied = std::str::from_utf8(&secret).is_ok_and(|secret| {
        let auth = &outbound.provider.auth;
        apply_credential(&mut headers, auth, outbound.used, secret).is_ok()
    });
    if applied {
        return Ok(Some((headers, None, taken)));
    }
    // Enabled since this request took it, or made ready for a destination no
    // longer in use: the next one judges it anew.
    if !state.pool.unchanged(taken) || state.superseded(outbound.provider) {
        return Ok(None);
    }
    tracing::error!(
        account_id = account.id,
        reason = UNUSABLE_SECRET,
        "disabling the account"
    );
    let disabled = state
        .store
        .disable_account_holding(account.id, &sealed, UNUSABLE_SECRET)
        .await;
    log_failure(disabled, &outbound.provider.id);
    Ok(None)
}

/// Whether the account's kind is the one the provider's `auth` takes.
pub(crate) fn fits(provider: &ProviderConfig, account: &Account) -> bool {
    (provider.auth == AuthStyle::ChatGpt) == (account.kind == AccountKind::ChatGpt)
}

/// Recording what happened to an account must not cost the caller the reply.
fn log_failure(recorded: Result<(), StoreError>, provider: &str) {
    if let Err(error) = recorded {
        log_unrecorded(provider, &error);
    }
}

/// Rests or wakes the account for what came of an attempt. What a destination
/// no longer in use did says nothing about the one that is.
fn report(state: &AppState, outbound: &Outbound<'_>, taken: Taken, outcome: &Outcome) {
    if !state.superseded(outbound.provider) {
        log_failure(state.pool.report(taken, outcome), &outbound.provider.id);
    }
}

/// Why an attempt brought no reply.
pub(super) enum Failure {
    /// The caller's body broke off.
    Caller,
    /// A streamed body's upload shares the wait with the provider, so either
    /// side may be to blame.
    Unattributed,
    /// A connect error, or no headers in time.
    Provider,
}

/// The errors behind `error`, outermost first: they tell a DNS failure, a TLS
/// failure and a refused connection apart. A certificate error names the host it
/// expected, so the host is taken out.
fn cause_chain(error: &dyn std::error::Error, host: Option<&str>) -> Option<String> {
    let causes: Vec<String> = std::iter::successors(error.source(), |cause| cause.source())
        .map(ToString::to_string)
        .collect();
    let chain = causes.join(": ");
    let chain = match host {
        Some(host) => chain.replace(host, "<host>"),
        None => chain,
    };
    Some(chain).filter(|chain| !chain.is_empty())
}

/// Waits for the reply's status and headers, for at most the idle timeout.
pub(super) async fn send(
    state: &AppState,
    request: RequestBuilder,
    host: Option<String>,
    idle: Duration,
    streamed: Option<Streamed>,
    provider: &str,
    account_id: i64,
) -> Result<reqwest::Response, Failure> {
    let attempt = Attempt::begin(state, account_id);
    let sent = tokio::time::timeout(idle, request.send()).await;
    let (reason, cause) = match sent {
        Ok(Ok(mut reply)) => {
            let now = state.clock.now();
            let outcome = classify_at(Some(reply.status()), reply.headers(), now);
            attempt.ended(Came::of(&outcome));
            reply.extensions_mut().insert(IdleTimeout(idle));
            return Ok(reply);
        }
        // The URL is dropped from the error: a query may hold a secret.
        Ok(Err(error)) => {
            let error = error.without_url();
            (error.to_string(), cause_chain(&error, host.as_deref()))
        }
        Err(_) => ("timed out before the response headers".to_string(), None),
    };
    tracing::warn!(provider, account_id, reason, cause, "no reply");
    Err(match streamed {
        Some(upload) if upload.caller_failed() => Failure::Caller,
        Some(_) => Failure::Unattributed,
        None => {
            attempt.ended(Came::NoReply);
            Failure::Provider
        }
    })
}

/// Tries the provider's accounts in order. Returns the first reply that does not
/// count against its account, else the latest reply there was, with the id of the
/// account that got it, also when the store fails before the next account can be
/// tried. Nothing has reached the caller at that point.
pub(super) async fn run(
    state: &AppState,
    outbound: &Outbound<'_>,
    body: RequestBody,
    attempts: &mut u32,
) -> Result<(reqwest::Response, i64), Refusal> {
    let provider = outbound.provider.id.as_str();
    let idle = Duration::from_secs(outbound.provider.idle_timeout_secs);
    let mut body = body;
    let mut last = None;
    let mut unreachable = false;
    // Accounts that answered 401, to cool if a later one serves the request.
    let mut rejected = Vec::new();

    let session = outbound.session.as_ref();
    // What the conversation is bound to now, which the reply may move.
    let bound = match session {
        Some(session) => state.pool.bound(provider, session).await,
        None => None,
    };
    for account in state.pool.candidates(provider, bound).await? {
        if body.is_spent() {
            break;
        }
        let taken = state.pool.taken(account.id);
        let (headers, used, mut taken) =
            match credentialed(state, outbound, &account, taken, &mut unreachable).await {
                Ok(Some(headers)) => headers,
                Ok(None) => continue,
                // A reply in hand is not given up because the store then fails.
                Err(refusal) => return last.ok_or(refusal),
            };
        let request = state
            .http
            .request(outbound.method.clone(), outbound.url.clone())
            .headers(headers);
        let (request, streamed) = body.attach(request);
        *attempts += 1;

        let host = outbound.url.host_str().map(str::to_string);
        match send(state, request, host, idle, streamed, provider, account.id).await {
            Ok(mut reply) => {
                let now = state.clock.now();
                let mut outcome = classify_at(Some(reply.status()), reply.headers(), now);
                if outcome == Outcome::AuthRejected && body.can_resend() {
                    let again = match &used {
                        Some(used) => {
                            let call = Call {
                                state,
                                outbound,
                                account: &account,
                                idle,
                            };
                            unauthorized::retry(&call, used, &mut body, attempts).await
                        }
                        None => Ok(Retry::Stand),
                    };
                    match again {
                        Ok(Retry::Stand) => {}
                        Ok(Retry::Next) => {
                            last = Some((reply, account.id));
                            continue;
                        }
                        Ok(Retry::NoReply(again)) => {
                            // The 401 is still the latest reply.
                            taken = again.unwrap_or(taken);
                            report(state, outbound, taken, &Outcome::Transient);
                            unreachable = true;
                            last = Some((reply, account.id));
                            continue;
                        }
                        Ok(Retry::Reply(second, again)) => {
                            taken = again.unwrap_or(taken);
                            let now = state.clock.now();
                            outcome = classify_at(Some(second.status()), second.headers(), now);
                            reply = second;
                        }
                        // A reply in hand is not given up because the store fails.
                        Err(_) => return Ok((reply, account.id)),
                    }
                }
                report(state, outbound, taken, &outcome);
                if outcome == Outcome::Ok && !state.superseded(outbound.provider) {
                    state.pool.confirm_rejected(&rejected);
                    if let Some(session) = session {
                        state.pool.bind(provider, session, bound, account.id);
                    }
                }
                if outcome == Outcome::AuthRejected {
                    rejected.push(taken);
                }
                if matches!(outcome, Outcome::Ok | Outcome::Other) {
                    return Ok((reply, account.id));
                }
                tracing::warn!(
                    provider,
                    account_id = account.id,
                    ?outcome,
                    "account failed"
                );
                last = Some((reply, account.id));
            }
            Err(Failure::Caller) => return Err(unreadable()),
            Err(Failure::Unattributed) => unreachable = true,
            Err(Failure::Provider) => {
                report(state, outbound, taken, &Outcome::Transient);
                unreachable = true;
            }
        }
    }

    match last {
        Some(found) => Ok(found),
        None if unreachable => {
            let message = "the provider could not be reached";
            Err(Refusal::new(GatewayErrorKind::UpstreamUnavailable, message))
        }
        None => {
            let message = "no account is available for this provider";
            Err(Refusal::new(GatewayErrorKind::NoAccount, message))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("{text}")]
    struct Layer {
        text: &'static str,
        #[source]
        source: Option<Box<Layer>>,
    }

    fn layer(text: &'static str, source: Option<Layer>) -> Layer {
        let source = source.map(Box::new);
        Layer { text, source }
    }

    #[test]
    fn the_cause_chain_joins_every_source_and_hides_the_host() {
        let inner = layer("certificate not valid for zz-host.test", None);
        let error = layer("sending failed", Some(layer("connect", Some(inner))));

        let chain = cause_chain(&error, Some("zz-host.test"));

        let expected = "connect: certificate not valid for <host>";
        assert_eq!(chain.as_deref(), Some(expected));
        assert_eq!(cause_chain(&layer("alone", None), None), None);
    }
}
