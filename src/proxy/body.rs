//! The caller's body: held in memory so it can be sent to another account, or,
//! past the limit or without memory for it, streamed to one account only.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::Poll;
use std::time::Duration;

use axum::body::{Body, BodyDataStream, Bytes, HttpBody};
use axum::http::header;
use futures_util::{StreamExt, stream};
use reqwest::RequestBuilder;

use super::Refusal;
use super::load::Kept;
use crate::wire::GatewayErrorKind;

/// The largest body kept in memory for another attempt.
const REPLAY_LIMIT: usize = 33_554_432;

/// How long a refused request's body is still taken, and how long it may pause.
const DISCARD_WAIT: Duration = Duration::from_secs(10);
const DISCARD_PAUSE: Duration = Duration::from_millis(500);

pub(super) enum RequestBody {
    /// `length` is absent when the caller declared none, so that each attempt
    /// uses the framing the caller used.
    Replayable {
        bytes: Bytes,
        length: Option<u64>,
        kept: Kept,
    },
    /// Too large to keep: what was already read, then the rest.
    Once {
        read: Vec<Bytes>,
        rest: BodyDataStream,
        length: Option<u64>,
        kept: Kept,
    },
    /// A request without a body must not gain one.
    Absent,
    /// A streamed body after its one attempt.
    Spent,
}

/// The upload of a streamed body, to be watched while waiting for the reply.
pub(super) struct Streamed {
    upload: Arc<Upload>,
}

#[derive(Default)]
struct Upload {
    failed: AtomicBool,
    /// All of it has been handed on.
    done: AtomicBool,
    sent: AtomicU64,
}

impl Streamed {
    /// The caller's side broke off: the provider is not to blame.
    pub(super) fn caller_failed(&self) -> bool {
        self.upload.failed.load(Ordering::SeqCst)
    }

    /// The caller did its part, so a silence is the provider's.
    pub(super) fn is_done(&self) -> bool {
        self.upload.done.load(Ordering::SeqCst)
    }
}

impl Upload {
    /// Of a body of known `length` nobody asks for more after its last byte.
    fn add(&self, bytes: u64, length: Option<u64>) {
        let sent = self.sent.fetch_add(bytes, Ordering::SeqCst) + bytes;
        if length == Some(sent) {
            self.done.store(true, Ordering::SeqCst);
        }
    }
}

/// Takes the rest of a refused request's body and drops it, for a while. A
/// caller that is still sending would find the connection closed otherwise,
/// and not read the answer.
pub(super) async fn discard(body: Body) {
    let mut rest = body.into_data_stream();
    let mut size = 0;
    let all = async {
        while let Ok(Some(Ok(part))) = tokio::time::timeout(DISCARD_PAUSE, rest.next()).await {
            size += part.len();
            if size > REPLAY_LIMIT {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(DISCARD_WAIT, all).await;
}

/// The answer when the caller's body breaks off or stalls.
pub(super) fn unreadable() -> Refusal {
    let message = "the request body could not be read";
    Refusal::new(GatewayErrorKind::BadRequest, message)
}

impl RequestBody {
    /// Reads the body, up to the limit and as far as `kept` has memory for it,
    /// waiting at most `idle` for each part.
    pub(super) async fn read(
        body: Body,
        declared_length: bool,
        idle: Duration,
        mut kept: Kept,
    ) -> Result<RequestBody, Refusal> {
        let length = body.size_hint().exact();
        if length == Some(0) && !declared_length {
            return Ok(RequestBody::Absent);
        }
        let mut rest = body.into_data_stream();
        let oversize = |size: u64| size > REPLAY_LIMIT as u64;
        if length.is_some_and(oversize) {
            let read = Vec::new();
            return Ok(RequestBody::Once {
                read,
                rest,
                length,
                kept,
            });
        }
        // Memory that is not written to yet costs nothing.
        let declared = length.and_then(|length| usize::try_from(length).ok());
        let mut whole = Vec::with_capacity(declared.unwrap_or_default());
        while let Some(chunk) = tokio::time::timeout(idle, rest.next())
            .await
            .map_err(|_| unreadable())?
        {
            let chunk = chunk.map_err(|_| unreadable())?;
            if whole.len() + chunk.len() > REPLAY_LIMIT || !kept.grow(chunk.len() as u64) {
                let read = [packed(whole), chunk];
                return Ok(RequestBody::Once {
                    read: read.into_iter().filter(|part| !part.is_empty()).collect(),
                    rest,
                    length,
                    kept,
                });
            }
            whole.extend_from_slice(&chunk);
        }
        let bytes = packed(whole);
        Ok(RequestBody::Replayable {
            bytes,
            length,
            kept,
        })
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
            RequestBody::Replayable {
                bytes,
                length,
                kept,
            } => {
                *self = RequestBody::Replayable {
                    bytes: bytes.clone(),
                    length,
                    kept,
                };
                (replay(request, bytes, length), None)
            }
            RequestBody::Once {
                read,
                rest,
                length,
                kept,
            } => {
                let upload = Arc::new(Upload::default());
                let (noted, ended) = (upload.clone(), upload.clone());
                let whole = stream::iter(read.into_iter().map(Ok))
                    .chain(rest)
                    .inspect(move |part| {
                        // Until all is sent, for what was read before.
                        let _kept = &kept;
                        match part {
                            Ok(part) => noted.add(part.len() as u64, length),
                            Err(_) => noted.failed.store(true, Ordering::SeqCst),
                        }
                    })
                    .chain(stream::poll_fn(move |_| {
                        ended.done.store(true, Ordering::SeqCst);
                        Poll::Ready(None)
                    }));
                let body = reqwest::Body::wrap_stream(whole);
                let request = framed(request, length).body(body);
                (request, Some(Streamed { upload }))
            }
            RequestBody::Spent => (request, None),
        }
    }
}

/// Without the spare room it grew by, which is not counted.
fn packed(whole: Vec<u8>) -> Bytes {
    Bytes::from(whole.into_boxed_slice())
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

#[cfg(test)]
mod tests;
