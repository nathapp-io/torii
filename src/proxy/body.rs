//! The caller's body: held in memory so it can be sent to another account, or,
//! past the limit, streamed to one account only.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::{Body, BodyDataStream, Bytes, HttpBody};
use axum::http::header;
use futures_util::{StreamExt, stream};
use reqwest::RequestBuilder;

use super::Refusal;
use crate::wire::GatewayErrorKind;

/// The largest body kept in memory for another attempt.
const REPLAY_LIMIT: usize = 33_554_432;

pub(super) enum RequestBody {
    /// `length` is absent when the caller declared none, so that each attempt
    /// uses the framing the caller used.
    Replayable { bytes: Bytes, length: Option<u64> },
    /// Too large to keep: what was already read, then the rest.
    Once {
        read: Vec<Bytes>,
        rest: BodyDataStream,
        length: Option<u64>,
    },
    /// A request without a body must not gain one.
    Absent,
    /// A streamed body after its one attempt.
    Spent,
}

/// The upload of a streamed body, to be watched while waiting for the reply.
pub(super) struct Streamed {
    failed: Arc<AtomicBool>,
}

impl Streamed {
    /// The caller's side broke off: the provider is not to blame.
    pub(super) fn caller_failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }
}

/// The answer when the caller's body breaks off or stalls.
pub(super) fn unreadable() -> Refusal {
    let message = "the request body could not be read";
    Refusal::new(GatewayErrorKind::BadRequest, message)
}

impl RequestBody {
    /// Reads the body, up to the limit, waiting at most `idle` for each part.
    pub(super) async fn read(
        body: Body,
        declared_length: bool,
        idle: Duration,
    ) -> Result<RequestBody, Refusal> {
        let length = body.size_hint().exact();
        if length == Some(0) && !declared_length {
            return Ok(RequestBody::Absent);
        }
        let mut rest = body.into_data_stream();
        let oversize = |size: u64| size > REPLAY_LIMIT as u64;
        if length.is_some_and(oversize) {
            let read = Vec::new();
            return Ok(RequestBody::Once { read, rest, length });
        }
        let mut kept = Vec::new();
        while let Some(chunk) = tokio::time::timeout(idle, rest.next())
            .await
            .map_err(|_| unreadable())?
        {
            let chunk = chunk.map_err(|_| unreadable())?;
            if kept.len() + chunk.len() > REPLAY_LIMIT {
                let read = vec![Bytes::from(kept), chunk];
                return Ok(RequestBody::Once { read, rest, length });
            }
            kept.extend_from_slice(&chunk);
        }
        let bytes = Bytes::from(kept);
        Ok(RequestBody::Replayable { bytes, length })
    }

    /// Whether the body can go to the same account a second time.
    pub(super) fn can_resend(&self) -> bool {
        matches!(self, RequestBody::Replayable { .. } | RequestBody::Absent)
    }

    pub(super) fn is_spent(&self) -> bool {
        matches!(self, RequestBody::Spent)
    }

    /// Puts the body on a request. A replayable body stays for the next one.
    pub(super) fn attach(&mut self, request: RequestBuilder) -> (RequestBuilder, Option<Streamed>) {
        match std::mem::replace(self, RequestBody::Spent) {
            RequestBody::Absent => {
                *self = RequestBody::Absent;
                (request, None)
            }
            RequestBody::Replayable { bytes, length } => {
                *self = RequestBody::Replayable {
                    bytes: bytes.clone(),
                    length,
                };
                (replay(request, bytes, length), None)
            }
            RequestBody::Once { read, rest, length } => {
                let failed = Arc::new(AtomicBool::new(false));
                let request = stream_once(request, read, rest, length, failed.clone());
                (request, Some(Streamed { failed }))
            }
            RequestBody::Spent => (request, None),
        }
    }
}

/// Declares the length the caller declared.
fn framed(request: RequestBuilder, length: Option<u64>) -> RequestBuilder {
    match length {
        Some(length) => request.header(header::CONTENT_LENGTH, length),
        None => request,
    }
}

/// A body of unknown length is sent as a stream, which keeps it chunked.
fn replay(request: RequestBuilder, bytes: Bytes, length: Option<u64>) -> RequestBuilder {
    let request = framed(request, length);
    match length {
        Some(_) => request.body(bytes),
        None => {
            let whole = stream::iter([Ok::<_, axum::Error>(bytes)]);
            request.body(reqwest::Body::wrap_stream(whole))
        }
    }
}

/// Streams what was read and then the rest, noting in `failed` a broken body.
fn stream_once(
    request: RequestBuilder,
    read: Vec<Bytes>,
    rest: BodyDataStream,
    length: Option<u64>,
    failed: Arc<AtomicBool>,
) -> RequestBuilder {
    let whole = stream::iter(read.into_iter().map(Ok))
        .chain(rest)
        .inspect(move |part| {
            if part.is_err() {
                failed.store(true, Ordering::SeqCst);
            }
        });
    framed(request, length).body(reqwest::Body::wrap_stream(whole))
}
