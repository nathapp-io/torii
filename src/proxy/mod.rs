//! One request through the gateway: authenticate the caller, hold the key to
//! its limits, forward to an account that can answer, and relay the reply.

mod attempt;
mod body;
mod caller;
pub mod forward;
mod limit;
mod load;
mod record;
mod slowdown;
pub mod stream;
mod unauthorized;

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::response::Response;
use tokio::time::Instant;

use crate::AppState;
use crate::auth::{KeyHeader, extract_caller_key, is_gateway_key};
use crate::config::{AuthStyle, ProviderConfig, WireSetting};
use crate::pool::session_key;
use crate::store::{
    FoundKey, FoundProject, GatewayKey, StoreError, UNAVAILABLE_MESSAGE, log_unavailable,
};
use crate::usage::UsageTap;
use crate::wire::{GatewayErrorKind, Wire, detect, gateway_error};

pub(crate) use attempt::fits;
use attempt::{Outbound, forwarded_headers, with_user_agent};
use body::RequestBody;
use forward::{filter_response_headers, normalise_rest, upstream_url};
use limit::{over_limit, too_many};
pub use load::Load;
use record::{Recorder, RequestLog};
use slowdown::DELAY;
pub use slowdown::Slowdown;
use stream::{Finished, tee_body};

/// The only part of a ChatGPT provider that a gateway key may reach.
const CODEX_PREFIX: &str = "/backend-api/codex/";
const TAG_HEADER: &str = "x-torii-tag";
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

/// Why the gateway answers a request itself. The message goes to the caller.
struct Refusal {
    kind: GatewayErrorKind,
    message: &'static str,
}

impl Refusal {
    fn new(kind: GatewayErrorKind, message: &'static str) -> Refusal {
        Refusal { kind, message }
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

/// Handles `/p/{provider}/{*rest}` for every method.
pub async fn handle(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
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
    let mut log = RequestLog::new(received, at, found.map(|found| found.id.clone()), wire);
    let admitted = async {
        let (found, header) = match authenticate(&state, &head.headers).await {
            Ok(authenticated) => authenticated,
            Err(refusal) => {
                // Set first: a caller may leave during the delay.
                if refusal.kind == GatewayErrorKind::Unauthorized {
                    log.status = StatusCode::UNAUTHORIZED.as_u16();
                }
                let address = caller::address(peer, &head.headers, &state.config.trusted_proxies);
                slow_down(&state, address, &refusal).await;
                return Err(Answer::from(refusal));
            }
        };
        let FoundKey {
            key,
            limits,
            uncounted_since,
            project,
        } = found;
        log.key_id = Some(key.id);
        let provider = permitted(&state, &key, &project, &provider)?;
        let headers = forwarded_headers(provider, head.headers.clone());
        forwardable(&head.method, head.uri.query(), &headers)?;
        let rest = rest
            .map_err(|_| Refusal::new(GatewayErrorKind::BadRequest, "the path is not allowed"))?;
        reachable(provider, &head.method, &rest)?;
        // Before the body is read or an account is touched. The place is taken
        // before the limits are checked, so that it also bounds how far
        // requests at the same moment can pass them.
        let project_id = project.id;
        let cap = &state.config.load;
        match state.load.enter(key.id, project_id, cap) {
            Ok(slot) => log.slot = Some(slot),
            Err(scope) => return Err(Answer::Ready(too_many(wire, scope, cap))),
        }
        if let Some(refused) =
            over_limit(&state, key.id, limits, uncounted_since, project, wire).await?
        {
            return Err(Answer::Ready(refused));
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

/// How a request that is not forwarded is answered.
enum Answer {
    Refused(Refusal),
    Ready(Response),
}

impl From<Refusal> for Answer {
    fn from(refusal: Refusal) -> Answer {
        Answer::Refused(refusal)
    }
}

impl Answer {
    fn into_response(self, wire: Wire) -> Response {
        match self {
            Answer::Refused(refusal) => gateway_error(wire, refusal.kind, refusal.message),
            Answer::Ready(response) => response,
        }
    }
}

/// Delays the refusal of an address that keeps failing. A good key never waits.
async fn slow_down(state: &AppState, address: std::net::IpAddr, refusal: &Refusal) {
    let bad_key = refusal.kind == GatewayErrorKind::Unauthorized;
    if bad_key && state.slowdown.failed(address, Instant::now()) {
        tokio::time::sleep(DELAY).await;
    }
}

/// An unknown key, a disabled one, one of a disabled project and a missing one
/// get the same answer.
async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(FoundKey, KeyHeader), Refusal> {
    let refused = || Refusal::new(GatewayErrorKind::Unauthorized, "invalid gateway key");
    // Checked before the database is asked, so that garbage costs no read.
    let presented = extract_caller_key(headers)
        .filter(|presented| is_gateway_key(&presented.secret))
        .ok_or_else(refused)?;
    let found = state
        .store
        .find_key(&presented.secret)
        .await?
        .filter(|found| found.key.enabled && found.project.enabled)
        .ok_or_else(refused)?;
    Ok((found, presented.header))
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
/// A query and the headers left are forwarded as written, so they must not carry
/// a gateway key.
fn forwardable(method: &Method, query: Option<&str>, headers: &HeaderMap) -> Result<(), Refusal> {
    if !FORWARDED_METHODS.contains(method) {
        let message = "that method is not allowed";
        return Err(Refusal::new(GatewayErrorKind::MethodNotAllowed, message));
    }
    if query.is_some_and(|query| query.contains(KEY_MARKER)) {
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

/// Refuses a path that the account's secret opens and a gateway key does not.
fn reachable(provider: &ProviderConfig, method: &Method, rest: &str) -> Result<(), Refusal> {
    // The access token opens the whole ChatGPT account, which a gateway key
    // must not: only the Codex backend is reachable, whatever the config says.
    let of_codex = || {
        let url = upstream_url(&provider.base_url, rest, None);
        url.path().starts_with(CODEX_PREFIX)
    };
    if provider.allow_paths.allows(method, rest)
        && (provider.auth != AuthStyle::ChatGpt || of_codex())
    {
        return Ok(());
    }
    let message = "that path is not allowed for this provider";
    Err(Refusal::new(GatewayErrorKind::Forbidden, message))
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
        .and_then(|value| record::tag(value.as_bytes(), KEY_MARKER));
    let declared_length = head.headers.contains_key(header::CONTENT_LENGTH);
    let idle = Duration::from_secs(provider.idle_timeout_secs);
    let kept = state.load.kept(state.config.load.body_memory);
    let body = match RequestBody::read(body, declared_length, idle, kept).await {
        Ok(body) => body,
        Err(refusal) => {
            let response = gateway_error(wire, refusal.kind, refusal.message);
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
    };
    // From here on the request is recorded, however it ends.
    let meta = RequestMeta {
        key_id: caller.key.id,
        project_id: caller.project_id,
        tag,
        provider: provider.id.clone(),
        account_id: None,
        may_bill,
    };
    let mut recorder = Recorder::new(state.clone(), log, meta, wire);
    match attempt::run(state, &outbound, body, recorder.attempts()).await {
        Ok((reply, account_id)) => {
            recorder.answered(account_id, reply.status());
            respond(reply, wire, recorder)
        }
        Err(refusal) => {
            let response = gateway_error(wire, refusal.kind, refusal.message);
            recorder.refused(refusal.kind, response.status());
            response
        }
    }
}

/// The reply's status and headers as received, and its body relayed.
fn respond(reply: reqwest::Response, wire: Wire, recorder: Recorder) -> Response {
    let status = reply.status();
    let mut headers = reply.headers().clone();
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let tap = UsageTap::new(
        wire,
        text(header::CONTENT_TYPE),
        text(header::CONTENT_ENCODING),
    );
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
