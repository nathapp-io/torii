//! The one retry after a 401 on a `chatgpt` account: the access token may have
//! been revoked early.

use std::time::Duration;

use axum::http::header::HeaderMap;

use super::Refusal;
use super::attempt::{Failure, Outbound, send};
use super::body::RequestBody;
use super::resend::Sends;
use crate::AppState;
use crate::auth::apply_chatgpt;
use crate::chatgpt::refresh::{self, Outcome, seconds};
use crate::chatgpt::tokens::ChatGptTokens;
use crate::pool::Taken;
use crate::store::Account;

/// Tokens obtained less long ago than this are not refreshed for a 401, so a
/// caller cannot make torii refresh over and over.
const MIN_AGE_SECS: i64 = 10 * 60;

#[cfg(test)]
mod tests;

/// What the attempt on one account is, for the retry.
pub(super) struct Call<'a> {
    pub state: &'a AppState,
    pub outbound: &'a Outbound<'a>,
    pub account: &'a Account,
    pub idle: Duration,
}

/// What came of the retry.
pub(super) enum Retry {
    /// The 401 stands and is handled as any 401.
    Stand,
    /// Go on to the next account; the 401 is the latest reply.
    Next,
    /// The request was sent again and got no reply, and why.
    NoReply(Option<Taken>, Failure),
    /// The reply to the request sent again.
    Reply(reqwest::Response, Option<Taken>),
}

enum Ready {
    /// The headers, and for a replacement sign-in the pool generation taken
    /// before it was read.
    Send(HeaderMap, Option<Taken>),
    Stand,
    Next,
}

/// Judges the 401 and, when the request may go again, sends it.
pub(super) async fn retry(
    call: &Call<'_>,
    used: &[u8],
    body: &mut RequestBody,
    sends: &mut Sends,
) -> Result<Retry, Refusal> {
    let (headers, taken) = match ready(call, used).await? {
        Ready::Send(headers, taken) => (headers, taken),
        Ready::Stand => return Ok(Retry::Stand),
        Ready::Next => return Ok(Retry::Next),
    };
    let outbound = call.outbound;
    let request = call
        .state
        .http
        .request(outbound.method.clone(), outbound.url.clone())
        .headers(headers);
    let (request, _) = body.attach(request);
    sends.count += 1;
    let host = outbound.url.host_str().map(str::to_string);
    let (provider, id) = (outbound.provider.id.as_str(), call.account.id);
    match send(call.state, request, host, call.idle, None, provider, id).await {
        Ok(reply) => Ok(Retry::Reply(reply, taken)),
        Err(failure) => Ok(Retry::NoReply(taken, failure)),
    }
}

/// Headers for the second request, or why there is none.
async fn ready(call: &Call<'_>, used: &[u8]) -> Result<Ready, Refusal> {
    let state = call.state;
    let id = call.account.id;
    let Some((now, taken)) = usable(call).await? else {
        return Ok(Ready::Next);
    };
    if now != used {
        return Ok(with(call, &now, taken));
    }
    let tokens = state
        .master
        .open(call.account, used)
        .ok()
        .and_then(|secret| ChatGptTokens::from_json(&secret));
    let Some(tokens) = tokens else {
        return Ok(Ready::Stand);
    };
    let age = seconds(state.clock.now()).saturating_sub(tokens.obtained_at);
    let held = state
        .chatgpt
        .refreshes
        .held_back(id, used, state.clock.now());
    if age < MIN_AGE_SECS || held {
        return Ok(Ready::Stand);
    }
    let outcome = refresh::refresh(state, call.account, used, tokens).await;
    let Some((now, taken)) = usable(call).await? else {
        return Ok(Ready::Next);
    };
    if now != used {
        return Ok(with(call, &now, taken));
    }
    Ok(match outcome {
        Outcome::Ended => Ready::Next,
        _ => Ready::Stand,
    })
}

/// The stored secret, unless the account is gone, disabled or without one, or
/// the secret is for a destination that came after this request's.
async fn usable(call: &Call<'_>) -> Result<Option<(Vec<u8>, Taken)>, Refusal> {
    let state = call.state;
    let found = refresh::selected(state, call.account.id).await?;
    let Some((true, secret, taken)) = found else {
        return Ok(None);
    };
    if secret.is_empty() {
        return Ok(None);
    }
    Ok(Some((secret, taken)))
}

/// The request's headers with the stored tokens, if they may be sent.
fn with(call: &Call<'_>, sealed: &[u8], taken: Taken) -> Ready {
    let state = call.state;
    if state
        .chatgpt
        .refreshes
        .locally_ended(call.account.id, sealed)
        || state.secret_is_for_elsewhere(call.outbound.provider, call.account)
    {
        return Ready::Stand;
    }
    let tokens = state
        .master
        .open(call.account, sealed)
        .ok()
        .and_then(|secret| ChatGptTokens::from_json(&secret));
    let Some(tokens) = tokens else {
        return Ready::Stand;
    };
    let mut headers = call.outbound.headers.clone();
    match apply_chatgpt(&mut headers, &tokens.access_token, &tokens.account_id) {
        Ok(()) => Ready::Send(headers, Some(taken)),
        Err(_) => Ready::Stand,
    }
}
