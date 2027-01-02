//! The ledger row of one request, filled in as the request goes along and
//! recorded when it is dropped. So it is written once however the request ends,
//! also when the caller goes away before there is a reply.

use std::sync::Arc;
use std::time::SystemTime;

use axum::http::{HeaderMap, Method, StatusCode};
use tokio::time::Instant;

use super::load::Slot;
use super::resend::Sends;
use super::stream::Finished;
use super::{KEY_MARKER, REQUEST_ID_HEADER, RequestMeta};
use crate::AppState;
use crate::metrics::Requests;
use crate::store::{LedgerRow, cost};
use crate::usage::Usage;
use crate::wire::{GatewayErrorKind, Wire};

/// The status recorded when the caller left before there was one.
const CALLER_GONE: u16 = 499;
const TAG_MAX_CHARS: usize = 64;
const MODEL_MAX_CHARS: usize = 128;
const PROVIDER_ID_MAX_CHARS: usize = 128;
/// Where a provider names the request, the first that can be kept: a torii behind
/// this one, then OpenAI and many others, then Anthropic, then Cloudflare for a
/// provider behind it that gives no id.
const PROVIDER_ID_HEADERS: [&str; 4] = [REQUEST_ID_HEADER, "x-request-id", "request-id", "cf-ray"];

/// The one log line of a request, written when it is dropped, so also when the
/// caller goes away. It holds nothing of the request's path, query, headers or
/// body.
pub(super) struct RequestLog {
    /// Names the request to the caller, in the log and in the ledger.
    id: String,
    received: Instant,
    /// Arrival by the gateway clock, before admission or a buffered upload.
    at: SystemTime,
    pub(super) key_id: Option<i64>,
    /// A configured provider id.
    provider: Option<String>,
    account_id: Option<i64>,
    wire: Wire,
    pub(super) status: u16,
    /// The status is the provider's, which may be any.
    answered: bool,
    sends: Sends,
    /// Here, as this lives as long as the request: to the end of the reply.
    pub(super) slot: Option<Slot>,
    ended: Arc<Requests>,
}

impl RequestLog {
    pub(super) fn new(
        id: String,
        received: Instant,
        at: SystemTime,
        provider: Option<String>,
        wire: Wire,
        ended: Arc<Requests>,
    ) -> RequestLog {
        RequestLog {
            id,
            received,
            at,
            key_id: None,
            provider,
            account_id: None,
            wire,
            status: CALLER_GONE,
            answered: false,
            sends: Sends::default(),
            slot: None,
            ended,
        }
    }

    fn latency_ms(&self) -> u64 {
        u64::try_from(self.received.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl Drop for RequestLog {
    fn drop(&mut self) {
        let left = !self.answered && self.status == CALLER_GONE;
        let status = (!left).then_some(self.status);
        self.ended.ended(self.provider.as_deref(), status);
        // A field with no value is left out of the line.
        tracing::info!(
            request_id = self.id,
            key_id = self.key_id,
            provider = self.provider.as_deref(),
            account_id = self.account_id,
            wire = self.wire.name(),
            status = self.status,
            latency_ms = self.latency_ms(),
            attempts = self.sends.count,
            "request"
        );
    }
}

pub(super) struct Recorder {
    state: AppState,
    log: RequestLog,
    /// When the request arrived, by the gateway's clock.
    at: SystemTime,
    meta: RequestMeta,
    wire: Wire,
    completed: bool,
    usage: Usage,
    provider_request_id: Option<String>,
    /// Whether the request gets a row.
    counted: bool,
}

impl Recorder {
    pub(super) fn new(state: AppState, log: RequestLog, meta: RequestMeta, wire: Wire) -> Recorder {
        Recorder {
            at: log.at,
            state,
            log,
            meta,
            wire,
            completed: false,
            usage: Usage::default(),
            provider_request_id: None,
            counted: true,
        }
    }

    /// Counts how often the request is sent.
    pub(super) fn sends(&mut self) -> &mut Sends {
        &mut self.log.sends
    }

    fn row(&self) -> LedgerRow {
        let model = self.usage.model.as_ref();
        let price = model.and_then(|model| {
            let provider = self.state.config.providers.get(&self.meta.provider)?;
            provider.prices.get(model)
        });
        LedgerRow {
            at: self.at,
            key_id: self.meta.key_id,
            project_id: self.meta.project_id,
            tag: self.meta.tag.clone(),
            provider: self.meta.provider.clone(),
            account_id: self.meta.account_id,
            wire: self.wire,
            status: self.log.status,
            latency_ms: self.log.latency_ms(),
            completed: self.completed,
            cost_usd: cost(&self.usage, price),
            usage: Usage {
                model: None,
                ..self.usage
            },
            billable: self.meta.may_bill
                && self.log.sends.may_have_arrived()
                && billable_status(self.log.status, self.log.answered),
            provider_request_id: self.provider_request_id.clone(),
            // The provider chose this text, so its length is bounded here, and
            // NUL, which PostgreSQL text cannot hold, is taken out. The price
            // above was looked up by the name as it came.
            model: model.map(|name| {
                let kept = name.chars().filter(|&c| c != '\0');
                kept.take(MODEL_MAX_CHARS).collect()
            }),
        }
    }

    /// The account's reply, with this status, is being passed to the caller.
    pub(super) fn answered(&mut self, account_id: i64, status: StatusCode, headers: &HeaderMap) {
        self.provider_request_id = provider_request_id(headers);
        self.meta.account_id = Some(account_id);
        self.log.account_id = Some(account_id);
        self.log.status = status.as_u16();
        self.log.answered = true;
    }

    /// The gateway answers itself because no account brought a reply. When the
    /// store could not be used before any account was tried, the request is
    /// not counted, so that retries in an outage do not use up a limit.
    pub(super) fn refused(mut self, kind: GatewayErrorKind, status: StatusCode) {
        self.log.status = status.as_u16();
        self.counted = kind != GatewayErrorKind::StoreUnavailable || self.log.sends.count > 0;
    }

    /// The reply body ended.
    pub(super) fn ended(mut self, finished: Finished) {
        self.completed = finished.completed;
        self.usage = finished.usage;
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if self.counted {
            let id = self.log.id.clone();
            self.state.store.record_as(id, self.row());
        }
    }
}

/// Whether a status is one a provider may bill for: a reply that says it did
/// the work, or a caller that left before there was a reply, which the provider
/// may still bill.
fn billable_status(status: u16, answered: bool) -> bool {
    (200..=299).contains(&status) || (!answered && status == CALLER_GONE)
}

/// Whether the method and path allow a provider to bill for a request. Only a
/// `POST` asks for work that is charged for, and the paths that count tokens
/// cost nothing.
pub(super) fn may_bill(method: &Method, rest: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    let last = rest
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    // Gemini names the call it counts with after a colon.
    last != "count_tokens" && last != "input_tokens" && !last.ends_with(":countTokens")
}

/// The first characters of the caller's tag.
pub(super) fn tag(value: &[u8]) -> Option<String> {
    short(value, TAG_MAX_CHARS)
}

/// What the provider calls the request, if its reply says.
fn provider_request_id(headers: &HeaderMap) -> Option<String> {
    PROVIDER_ID_HEADERS
        .iter()
        .find_map(|name| short(headers.get(*name)?.as_bytes(), PROVIDER_ID_MAX_CHARS))
}

/// The first `most` characters of a header's value. One with control
/// characters, not in UTF-8, or holding what looks like a gateway key is not
/// kept.
fn short(value: &[u8], most: usize) -> Option<String> {
    let text = std::str::from_utf8(value).ok()?;
    let refused =
        text.is_empty() || text.contains(KEY_MARKER) || text.chars().any(char::is_control);
    (!refused).then(|| text.chars().take(most).collect())
}

#[cfg(test)]
mod tests;
