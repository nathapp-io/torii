//! Sending a request to one account after another until one of them answers.

use std::time::Duration;

use axum::http::Method;
use axum::http::header::{self, HeaderMap, HeaderValue};
use reqwest::RequestBuilder;
use url::Url;

use super::body::{RequestBody, Streamed, unreadable};
use super::forward::{filter_request_headers, maybe_done, retry_forbidden};
use super::resend::{Sends, Unsettled};
use super::stream::IdleTimeout;
use super::unauthorized::{self, Call, Retry};
use super::{Refusal, forbid_retry};
use crate::AppState;
use crate::attempts::{Attempt, Came};
use crate::auth::{CHATGPT_ACCOUNT_ID, KeyHeader, apply_chatgpt, apply_credential};
use crate::chatgpt::refresh;
use crate::config::{AuthStyle, ProviderConfig};
use crate::pool::{Outcome, SessionKey, Taken, classify_at, retry_after};
use crate::quota;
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
    /// Whether a provider may bill for it, so that it must not be done twice.
    pub may_bill: bool,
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
                    report(state, outbound.provider, taken, &Outcome::Transient);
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
pub(super) fn report(state: &AppState, provider: &ProviderConfig, taken: Taken, outcome: &Outcome) {
    if !state.superseded(provider) {
        log_failure(state.pool.report(taken, outcome), &provider.id);
    }
}

/// Why an attempt brought no reply.
pub(super) enum Failure {
    /// The caller's body broke off.
    Caller,
    /// A streamed body's upload shares the wait with the provider, so either
    /// side may be to blame. `whole` when all of it was handed on, so that the
    /// provider may have done the work.
    Unattributed { whole: bool },
    /// There was no connection, so nothing was sent.
    Unreached,
    /// No headers in time, or a connection that was lost: the provider may have
    /// done the work, and may bill for it.
    Silent,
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
    let attempt = Attempt::begin(state, provider, account_id);
    let sent = tokio::time::timeout(idle, request.send()).await;
    let (reason, cause, silent, unreached) = match sent {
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
            (
                error.to_string(),
                cause_chain(&error, host.as_deref()),
                false,
                error.is_connect(),
            )
        }
        Err(_) => (
            "timed out before the response headers".to_string(),
            None,
            true,
            false,
        ),
    };
    tracing::warn!(provider, account_id, reason, cause, "no reply");
    // Only for the count: a wait that ran out during the upload, or an upload
    // that the caller broke off, may not be the provider's doing.
    let unclear = streamed
        .as_ref()
        .is_some_and(|upload| upload.caller_failed() || (silent && !upload.is_done()));
    if !unclear {
        attempt.ended(Came::NoReply);
    }
    Err(match streamed {
        Some(upload) if upload.caller_failed() => Failure::Caller,
        Some(upload) => Failure::Unattributed {
            whole: upload.is_done() && !unreached,
        },
        None if unreached => Failure::Unreached,
        None => Failure::Silent,
    })
}

/// Whether the reply goes back to the caller as it is, with no further try on
/// any account. A provider's `x-should-retry: false` is about the credentials it
/// was asked with: a refused or spent account did no work, so the next one is
/// tried all the same, unless a torii marked the reply as maybe done.
fn stops(headers: &HeaderMap, outcome: &Outcome) -> bool {
    let did_nothing = matches!(outcome, Outcome::AuthRejected | Outcome::Quota { .. });
    retry_forbidden(headers) && (!did_nothing || maybe_done(headers))
}

/// Tries the provider's accounts in order, an account whose trouble may be short
/// more than once. A request that may have been done, and may be billed, is not
/// sent again. Returns the first reply that does not
/// count against its account, else the latest reply there was, with the id of the
/// account that got it, also when the store fails before the next account can be
/// tried. Nothing has reached the caller at that point. `refused` gets the
/// accounts that answered 401 or 403.
pub(super) async fn run(
    state: &AppState,
    outbound: &Outbound<'_>,
    body: RequestBody,
    sends: &mut Sends,
    refused: &mut Vec<Taken>,
) -> Result<(reqwest::Response, i64), Refusal> {
    let provider = outbound.provider.id.as_str();
    let idle = Duration::from_secs(outbound.provider.idle_timeout_secs);
    let mut body = body;
    let mut last = None;
    let mut unreachable = false;
    let mut maybe_done = false;
    let mut retries = state.retries.all();
    // Accounts that answered 401, to cool if a later one serves the request.
    let mut rejected = Vec::new();

    let session = outbound.session.as_ref();
    // What the conversation is bound to now, which the reply may move.
    let bound = match session {
        Some(session) => state.pool.bound(provider, session).await,
        None => None,
    };
    let choice = outbound.provider.choice();
    'accounts: for account in state.pool.candidates(provider, choice, bound).await? {
        if body.is_spent() {
            break;
        }
        // Dropped with the account, which then rests if nothing settled it.
        let mut failed: Option<Unsettled<'_>> = None;
        loop {
            // Read for each try: it may have been replaced during the wait.
            let taken = state.pool.taken(account.id);
            let (headers, used, mut taken) =
                match credentialed(state, outbound, &account, taken, &mut unreachable).await {
                    Ok(Some(headers)) => headers,
                    Ok(None) => break,
                    // A reply in hand is not given up because the store then fails.
                    Err(refusal) => return last.ok_or(refusal),
                };
            let request = state
                .http
                .request(outbound.method.clone(), outbound.url.clone())
                .headers(headers);
            let (request, streamed) = body.attach(request);
            sends.count += 1;

            let host = outbound.url.host_str().map(str::to_string);
            let sent = send(state, request, host, idle, streamed, provider, account.id).await;
            if let Some(failed) = failed.take() {
                failed.settle();
            }
            let mut reply = match sent {
                Ok(reply) => reply,
                Err(Failure::Caller) => return Err(unreadable()),
                Err(Failure::Unattributed { whole }) => {
                    unreachable = true;
                    maybe_done = whole && outbound.may_bill;
                    break;
                }
                Err(Failure::Unreached) => {
                    unreachable = true;
                    sends.unreached += 1;
                    failed = Some(Unsettled::new(state, outbound.provider, taken));
                    if retries
                        .wait(state, outbound.provider, account.id, None)
                        .await
                    {
                        continue;
                    }
                    break;
                }
                Err(Failure::Silent) => {
                    report(state, outbound.provider, taken, &Outcome::Transient);
                    unreachable = true;
                    maybe_done = outbound.may_bill;
                    if maybe_done {
                        break 'accounts;
                    }
                    break;
                }
            };
            let now = state.clock.now();
            let mut outcome = classify_at(Some(reply.status()), reply.headers(), now);
            let mut forbidden = stops(reply.headers(), &outcome);
            if !forbidden && outcome == Outcome::AuthRejected && body.can_resend() {
                let again = match &used {
                    Some(used) => {
                        let call = Call {
                            state,
                            outbound,
                            account: &account,
                            idle,
                        };
                        unauthorized::retry(&call, used, &mut body, sends).await
                    }
                    None => Ok(Retry::Stand),
                };
                match again {
                    Ok(Retry::Stand) => {}
                    Ok(Retry::Next) => {
                        last = Some((reply, account.id));
                        break;
                    }
                    Ok(Retry::NoReply(again, failure)) => {
                        // The 401 is still the latest reply.
                        taken = again.unwrap_or(taken);
                        unreachable = true;
                        last = Some((reply, account.id));
                        failed = Some(Unsettled::new(state, outbound.provider, taken));
                        if matches!(failure, Failure::Unreached) {
                            sends.unreached += 1;
                            if retries
                                .wait(state, outbound.provider, account.id, None)
                                .await
                            {
                                continue;
                            }
                        } else if outbound.may_bill {
                            maybe_done = true;
                            break 'accounts;
                        }
                        break;
                    }
                    Ok(Retry::Reply(second, again)) => {
                        taken = again.unwrap_or(taken);
                        let now = state.clock.now();
                        outcome = classify_at(Some(second.status()), second.headers(), now);
                        forbidden = stops(second.headers(), &outcome);
                        reply = second;
                    }
                    // A reply in hand is not given up because the store fails.
                    Err(_) => return Ok((reply, account.id)),
                }
            }
            if outbound.provider.auth == AuthStyle::ChatGpt {
                let limits = quota::codex(reply.headers(), state.clock.now());
                // Not every reply has them.
                if !limits.is_empty() {
                    let source = outbound.provider.quota_source();
                    state.pool.note_quota(taken, source, limits);
                }
            }
            if !forbidden && outcome == Outcome::Transient {
                tracing::warn!(
                    provider,
                    account_id = account.id,
                    ?outcome,
                    "account failed"
                );
                let asked = retry_after(reply.headers(), state.clock.now());
                last = Some((reply, account.id));
                failed = Some(Unsettled::new(state, outbound.provider, taken));
                if body.can_resend()
                    && retries
                        .wait(state, outbound.provider, account.id, asked)
                        .await
                {
                    continue;
                }
                break;
            }
            report(state, outbound.provider, taken, &outcome);
            if matches!(reply.status().as_u16(), 401 | 403) {
                refused.push(taken);
            }
            if outcome == Outcome::Ok && !state.superseded(outbound.provider) {
                state.pool.confirm_rejected(&rejected);
                if let Some(session) = session {
                    state.pool.bind(provider, session, bound, account.id);
                }
            }
            if outcome == Outcome::AuthRejected {
                rejected.push(taken);
            }
            if forbidden || matches!(outcome, Outcome::Ok | Outcome::Other) {
                return Ok((reply, account.id));
            }
            tracing::warn!(
                provider,
                account_id = account.id,
                ?outcome,
                "account failed"
            );
            last = Some((reply, account.id));
            break;
        }
    }

    match last {
        Some((mut reply, id)) => {
            // It is of an earlier try, and a later one may have been done.
            if maybe_done {
                // Remove provider connection options before adding our own
                // header, so a later pass cannot strip the retry decision.
                super::filter_response_headers(reply.headers_mut());
                forbid_retry(reply.headers_mut());
            }
            Ok((reply, id))
        }
        None if maybe_done => {
            let message = "the provider did not answer; it may have done the work, so the request \
                           was not sent again";
            Err(Refusal::maybe_done(message))
        }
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
mod tests;
