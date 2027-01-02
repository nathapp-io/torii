//! One request through the gateway: authenticate the caller, hold the key to
//! its limits, forward to an account that can answer, and relay the reply.

mod attempt;
mod authenticate;
mod body;
mod caller;
mod checked;
pub mod forward;
mod limit;
mod load;
mod reach;
mod record;
mod resend;
mod slowdown;
pub mod stream;
mod unauthorized;

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode, Uri};
use axum::response::Response;
use tokio::time::Instant;

use crate::AppState;
use crate::auth::KeyHeader;
use crate::config::{ProviderConfig, WireSetting};
use crate::pool::session_key;
use crate::refusals::Reason;
use crate::store::{
    FoundKey, FoundProject, GatewayKey, StoreError, UNAVAILABLE_MESSAGE, log_unavailable,
    new_request_id,
};
use crate::usage::UsageTap;
use crate::wire::{GatewayErrorKind, Wire, detect, gateway_error};

pub(crate) use attempt::fits;
use attempt::{Outbound, forwarded_headers, with_user_agent};
use authenticate::{Denied, authenticate, slow_down};
use body::RequestBody;
use forward::{filter_response_headers, normalise_rest, upstream_url};
use limit::{over_limit, too_many};
pub use load::{Kept, Load};
use reach::reachable;
use record::{Recorder, RequestLog};
pub use resend::Retries;
pub use slowdown::Slowdown;
use stream::{Finished, tee_body};

const TAG_HEADER: &str = "x-torii-tag";
const REQUEST_ID_HEADER: &str = "x-torii-request-id";
const KEY_MARKER: &str = "torii_";
/// Compared exactly: method names are case-sensitive.
pub(crate) const FORWARDED_METHODS: [Method; 7] = [
    Method::GET,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::HEAD,
    Method::OPTIONS,
];

/// What is known about a request being forwarded, for the record kept of it.
#[derive(Clone, Debug)]
pub struct RequestMeta {
    pub key_id: i64,
    /// The key's project when the request came.
    pub project_id: i64,
    pub tag: Option<String>,
    pub provider: String,
    /// The account whose reply the caller received, if any was.
    pub account_id: Option<i64>,
    /// Whether the request's method and path allow a provider to bill for it.
    pub may_bill: bool,
}

/// Has the caller not send the request again, as a provider may have done the
/// work already, and has a torii in front of this one not give it to another
/// account.
fn forbid_retry(headers: &mut HeaderMap) {
    headers.insert(forward::SHOULD_RETRY, HeaderValue::from_static("false"));
    headers.insert(forward::MAYBE_DONE, HeaderValue::from_static("true"));
}

/// Why the gateway answers a request itself. The message goes to the caller.
struct Refusal {
    kind: GatewayErrorKind,
    message: &'static str,
    /// Whether a provider may have done the work already.
    maybe_done: bool,
}

impl Refusal {
    fn new(kind: GatewayErrorKind, message: &'static str) -> Refusal {
        Refusal {
            kind,
            message,
            maybe_done: false,
        }
    }

    /// For a request that could be billed twice if the caller sent it again.
    fn maybe_done(message: &'static str) -> Refusal {
        Refusal {
            maybe_done: true,
            ..Refusal::new(GatewayErrorKind::UpstreamUnavailable, message)
        }
    }

    fn response(&self, wire: Wire) -> Response {
        let mut response = gateway_error(wire, self.kind, self.message);
        if self.maybe_done {
            forbid_retry(response.headers_mut());
        }
        response
    }
}

impl From<StoreError> for Refusal {
    fn from(error: StoreError) -> Refusal {
        // Never let through: keys and limits are not skipped or remembered.
        if error.is_unavailable() {
            log_unavailable(&error);
            return Refusal::new(GatewayErrorKind::StoreUnavailable, UNAVAILABLE_MESSAGE);
        }
        tracing::error!(%error, "store failed");
        Refusal::new(GatewayErrorKind::Internal, "the gateway store failed")
    }
}

/// Who is calling, and with which header the key arrived.
struct Caller {
    key: GatewayKey,
    project_id: i64,
    header: KeyHeader,
}

/// A request that may be forwarded.
struct Admitted<'a> {
    caller: Caller,
    provider: &'a ProviderConfig,
    rest: String,
    /// What is forwarded of the caller's headers, without any credential.
    headers: HeaderMap,
}

/// Handles `/p/{provider}/{*rest}` for every method. Each reply names the
/// request, also one that torii gives itself.
pub async fn handle(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    let id = new_request_id();
    let named = HeaderValue::from_str(&id).expect("hex digits are a header value");
    let mut response = answer(state, peer, request, id).await;
    // In place of one from a torii behind this one, which the ledger keeps.
    response.headers_mut().insert(REQUEST_ID_HEADER, named);
    response
}

async fn answer(state: AppState, peer: SocketAddr, request: Request, id: String) -> Response {
    let received = Instant::now();
    let at = state.clock.now();
    // Apart, because a borrow of the whole request cannot be held over a wait.
    let (head, body) = request.into_parts();
    // Taken from the raw URI: an extractor would percent-decode it.
    let path = head.uri.path();
    let path = path.strip_prefix("/p/").unwrap_or_default();
    let (provider, raw_rest) = path.split_once('/').unwrap_or((path, ""));
    let provider = provider.to_string();
    let rest = normalise_rest(raw_rest);
    let found = state.config.providers.get(&provider);
    let setting = found.map_or(WireSetting::Auto, |found| found.wire);
    let wire = match &rest {
        Ok(rest) => detect(&setting, rest),
        Err(_) => detect(&setting, ""),
    };
    // Only a configured id is logged: the caller chose the text in the path.
    let mut log = RequestLog::new(
        id,
        received,
        at,
        found.map(|found| found.id.clone()),
        wire,
        state.requests.clone(),
    );
    let admitted = async {
        let (found, header) = match authenticate(&state, &head.headers).await {
            Ok(authenticated) => authenticated,
            Err(denied) => {
                // All set first: a caller may leave during the delay.
                if let Denied::Key(key_id, reason) = denied {
                    log.status = StatusCode::UNAUTHORIZED.as_u16();
                    state.refusals.note(at, key_id, reason);
                    let proxies = &state.config.trusted_proxies;
                    slow_down(&state, caller::address(peer, &head.headers, proxies)).await;
                }
                return Err(Answer::Refused(denied.into(), None));
            }
        };
        let FoundKey {
            key,
            limits,
            uncounted_since,
            parallel,
            project,
            ..
        } = found;
        log.key_id = Some(key.id);
        let provider = permitted(&state, &key, &project, &provider)?;
        let headers = forwarded_headers(provider, head.headers.clone());
        forwardable(&head.method, &head.uri, &headers)?;
        let rest = rest
            .map_err(|_| Refusal::new(GatewayErrorKind::BadRequest, "the path is not allowed"))?;
        reachable(provider, &head.method, &rest, &headers)?;
        // Before the body is read or an account is touched. The place is taken
        // before the limits are checked, so that it also bounds how far
        // requests at the same moment can pass them.
        let project_id = project.id;
        let load = &state.config.load;
        let of_key = (key.id, parallel.or(load.parallel_per_key));
        let of_project = (project_id, project.parallel.or(load.parallel_per_project));
        match state.load.enter(of_key, of_project) {
            Ok(slot) => log.slot = Some(slot),
            Err((scope, cap)) => {
                let refused = too_many(wire, scope, cap);
                return Err(Answer::Ready(refused, Reason::Parallel));
            }
        }
        if let Some((refused, reason)) =
            over_limit(&state, key.id, limits, uncounted_since, project, wire).await?
        {
            return Err(Answer::Ready(refused, reason));
        }
        Ok(Admitted {
            caller: Caller {
                key,
                project_id,
                header,
            },
            provider,
            rest,
            headers,
        })
    };
    match admitted.await {
        Ok(admitted) => relay(&state, admitted, wire, head, body, log).await,
        Err(answer) => {
            if let Some(reason) = answer.reason() {
                state.refusals.note(at, log.key_id, reason);
            }
            // For who has a key, not for anyone.
            if log.key_id.is_some() {
                tokio::spawn(body::discard(body));
            }
            let response = answer.into_response(wire);
            log.status = response.status().as_u16();
            response
        }
    }
}

/// How a request that is not forwarded is answered, and what it is counted as,
/// if it is not counted yet.
enum Answer {
    Refused(Refusal, Option<Reason>),
    Ready(Response, Reason),
}

impl From<Refusal> for Answer {
    fn from(refusal: Refusal) -> Answer {
        let reason = match refusal.kind {
            GatewayErrorKind::Forbidden => Some(Reason::Forbidden),
            GatewayErrorKind::BadRequest
            | GatewayErrorKind::MethodNotAllowed
            | GatewayErrorKind::UnknownProvider => Some(Reason::Invalid),
            // The gateway's own trouble.
            _ => None,
        };
        Answer::Refused(refusal, reason)
    }
}

impl Answer {
    fn reason(&self) -> Option<Reason> {
        match self {
            Answer::Refused(_, reason) => *reason,
            Answer::Ready(_, reason) => Some(*reason),
        }
    }

    fn into_response(self, wire: Wire) -> Response {
        match self {
            Answer::Refused(refusal, _) => refusal.response(wire),
            Answer::Ready(response, _) => response,
        }
    }
}

/// The allow-lists of the key and of its project, both of which must allow the
/// provider, are checked first, so a restricted key cannot probe which
/// providers exist.
fn permitted<'a>(
    state: &'a AppState,
    key: &GatewayKey,
    project: &FoundProject,
    provider: &str,
) -> Result<&'a ProviderConfig, Refusal> {
    let allows = |list: &Option<Vec<String>>| {
        list.as_ref()
            .is_none_or(|list| list.iter().any(|name| name == provider))
    };
    if !allows(&key.providers) || !allows(&project.providers) {
        let message = "this key may not use that provider";
        return Err(Refusal::new(GatewayErrorKind::Forbidden, message));
    }
    state
        .config
        .providers
        .get(provider)
        .ok_or_else(|| Refusal::new(GatewayErrorKind::UnknownProvider, "no such provider"))
}

/// Refuses requests that would hand a secret to the wrong party. A provider
/// answers `TRACE` by echoing the headers, the account's credential among them,
/// and `CONNECT` asks for a tunnel, so only the listed methods are forwarded.
/// The path, the query and the headers left are forwarded as written, so they
/// must not carry a gateway key.
fn forwardable(method: &Method, uri: &Uri, headers: &HeaderMap) -> Result<(), Refusal> {
    if !FORWARDED_METHODS.contains(method) {
        let message = "that method is not allowed";
        return Err(Refusal::new(GatewayErrorKind::MethodNotAllowed, message));
    }
    if forward::holds(uri.path(), KEY_MARKER) {
        let message = "gateway keys are not accepted in the path";
        return Err(Refusal::new(GatewayErrorKind::BadRequest, message));
    }
    if uri
        .query()
        .is_some_and(|query| forward::holds(query, KEY_MARKER))
    {
        let message = "gateway keys are not accepted in the query string";
        return Err(Refusal::new(GatewayErrorKind::BadRequest, message));
    }
    let marker = KEY_MARKER.as_bytes();
    let holds_key =
        |value: &HeaderValue| value.as_bytes().windows(marker.len()).any(|w| w == marker);
    if headers.values().any(holds_key) {
        let message = "gateway keys are not accepted outside the key header";
        return Err(Refusal::new(GatewayErrorKind::BadRequest, message));
    }
    Ok(())
}

async fn relay(
    state: &AppState,
    admitted: Admitted<'_>,
    wire: Wire,
    head: Parts,
    body: Body,
    mut log: RequestLog,
) -> Response {
    let Admitted {
        caller,
        provider,
        rest,
        headers,
    } = admitted;
    let tag = head
        .headers
        .get(TAG_HEADER)
        .and_then(|value| record::tag(value.as_bytes()));
    let declared_length = head.headers.contains_key(header::CONTENT_LENGTH);
    let idle = Duration::from_secs(provider.idle_timeout_secs);
    let kept = state.load.kept(state.config.load.body_memory);
    let body = match RequestBody::read(body, declared_length, idle, kept).await {
        Ok(body) => body,
        Err(refusal) => {
            let response = refusal.response(wire);
            log.status = response.status().as_u16();
            return response;
        }
    };
    let may_bill = record::may_bill(&head.method, &rest);
    let outbound = Outbound {
        provider,
        used: caller.header,
        url: upstream_url(&provider.base_url, &rest, head.uri.query()),
        method: head.method,
        headers: with_user_agent(provider, headers),
        session: session_key(&head.headers),
        may_bill,
    };
    let key_id = caller.key.id;
    // From here on the request is recorded, however it ends.
    let meta = RequestMeta {
        key_id,
        project_id: caller.project_id,
        tag,
        provider: provider.id.clone(),
        account_id: None,
        may_bill,
    };
    let mut recorder = Recorder::new(state.clone(), log, meta, wire);
    match checked::run(state, &outbound, body, recorder.sends()).await {
        Ok((reply, account_id)) => {
            recorder.answered(account_id, reply.status(), reply.headers());
            let load = &state.config.load;
            let kept = state
                .load
                .for_reply(key_id, load.reply_memory(), load.reply_share());
            respond(reply, wire, recorder, kept)
        }
        Err(refusal) => {
            let response = refusal.response(wire);
            recorder.refused(refusal.kind, response.status());
            response
        }
    }
}

/// The reply's status and headers as received, and its body relayed.
fn respond(reply: reqwest::Response, wire: Wire, recorder: Recorder, kept: Kept) -> Response {
    let status = reply.status();
    let mut headers = reply.headers().clone();
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let tap = UsageTap::new(
        wire,
        text(header::CONTENT_TYPE),
        text(header::CONTENT_ENCODING),
    )
    .within(kept);
    filter_response_headers(&mut headers);
    let body = tee_body(reply, tap, move |finished: Finished| {
        recorder.ended(finished);
    });
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

#[cfg(test)]
mod tests;
