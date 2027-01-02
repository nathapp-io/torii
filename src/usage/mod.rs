//! Passive usage reader for provider replies. It is fed a copy of the reply
//! bytes as they stream past and reports token usage at the end. It never
//! changes the bytes and never fails: what it cannot read stays unknown.

mod anthropic;
mod billed;
mod openai_chat;
mod openai_responses;
pub mod sse;

use serde_json::Value;

use crate::proxy::Kept;
use crate::wire::Wire;
use sse::SseSplitter;

/// Some programs put it before text in UTF-8, where it means nothing.
const BYTE_ORDER_MARK: &[u8] = b"\xEF\xBB\xBF";
/// The largest non-streamed reply or individual stream event that is read.
pub(crate) const MAX_BODY_BYTES: usize = 8_388_608;
/// What a reply may take of it whether or not there is memory left, so that only
/// the use of large ones can go unread.
const UNCOUNTED_BYTES: usize = 65_536;

/// What a reply reported. `input` counts only tokens not read from cache.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Usage {
    pub model: Option<String>,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    /// The cost in USD, where the reply says what was billed.
    pub billed: Option<f64>,
}

/// How far a stream is towards its last event.
#[derive(Default)]
struct Ending {
    /// A chat reply gave its reason to stop. Its counts may follow.
    stopped: bool,
    /// Nothing of the reply is still to come.
    reached: bool,
}

impl Ending {
    /// Takes the next event of a stream.
    fn read(&mut self, wire: Wire, event: &Value) {
        let kind = event["type"].as_str().unwrap_or_default();
        self.reached |= match wire {
            Wire::AnthropicMessages => kind == "message_stop",
            Wire::OpenAiResponses => matches!(
                kind,
                "response.completed" | "response.incomplete" | "response.failed"
            ),
            Wire::OpenAiChat => {
                let mut choices = event["choices"].as_array().into_iter().flatten();
                self.stopped |= choices.any(|choice| choice["finish_reason"].is_string());
                // Some tools leave here, before the `[DONE]` that says no more.
                self.stopped && event["usage"].is_object()
            }
            Wire::Opaque => false,
        };
    }
}

enum Source {
    /// No type was named: the first character tells which it is.
    Unnamed,
    Stream(SseSplitter),
    Body(Vec<u8>),
    Unread,
}

pub struct UsageTap {
    source: Source,
    /// How much of a byte order mark was passed over; `None` past the start.
    mark: Option<usize>,
    wire: Wire,
    openai_total: Option<u64>,
    usage: Usage,
    ending: Ending,
    /// What the memory of a body is taken from; without it only its size counts.
    kept: Option<Kept>,
}

impl UsageTap {
    pub fn new(wire: Wire, content_type: Option<&str>, content_encoding: Option<&str>) -> UsageTap {
        let plain = content_encoding.is_none_or(|e| e.trim().eq_ignore_ascii_case("identity"));
        let source = if wire == Wire::Opaque || !plain {
            Source::Unread
        } else if content_type.is_none() {
            Source::Unnamed
        } else if content_type.is_some_and(is_event_stream) {
            Source::Stream(SseSplitter::default())
        } else {
            Source::Body(Vec::new())
        };
        UsageTap {
            source,
            mark: Some(0),
            wire,
            openai_total: None,
            usage: Usage::default(),
            ending: Ending::default(),
            kept: None,
        }
    }

    /// Has what is kept of the reply take its memory from `kept`.
    pub fn within(self, kept: Kept) -> UsageTap {
        UsageTap {
            kept: Some(kept),
            ..self
        }
    }

    /// Takes the next bytes of the reply, split at any point.
    pub fn feed(&mut self, chunk: &[u8]) {
        let chunk = self.past_mark(chunk);
        if matches!(self.source, Source::Unnamed) {
            // White space before it means nothing to either.
            let Some(first) = chunk.iter().find(|byte| !byte.is_ascii_whitespace()) else {
                return;
            };
            self.source = match first {
                b'{' | b'[' => Source::Body(Vec::new()),
                _ => Source::Stream(SseSplitter::default()),
            };
        }
        match &mut self.source {
            Source::Stream(splitter) => {
                splitter.dispatch(chunk, &mut self.kept, |event| {
                    // `[DONE]` and other non-JSON data carry no usage.
                    if self.wire == Wire::OpenAiChat && event.data.trim() == "[DONE]" {
                        self.ending.reached = true;
                    }
                    if let Ok(document) = serde_json::from_str(&event.data) {
                        read(
                            self.wire,
                            &document,
                            &mut self.usage,
                            &mut self.openai_total,
                        );
                        self.ending.read(self.wire, &document);
                    }
                });
            }
            Source::Body(body) => {
                if !keep(body, chunk, &mut self.kept) {
                    self.source = Source::Unread;
                    self.kept = None;
                }
            }
            Source::Unnamed | Source::Unread => {}
        }
    }

    pub fn finish(self) -> Usage {
        self.close().0
    }

    /// The usage, and whether what came of the reply was all of it. Of one that
    /// is not read, that is not known, and so false.
    pub fn close(mut self) -> (Usage, bool) {
        // What was cut short is no JSON, and counts nothing.
        if matches!(self.source, Source::Stream(_)) {
            self.feed(b"\r\r");
        } else if let Source::Body(body) = self.source
            && let Ok(document) = serde_json::from_slice(&body)
        {
            read(
                self.wire,
                &document,
                &mut self.usage,
                &mut self.openai_total,
            );
            self.ending.reached = true;
        }
        (self.usage, self.ending.reached)
    }

    /// `chunk` without what it holds of a byte order mark that starts the reply.
    fn past_mark<'a>(&mut self, mut chunk: &'a [u8]) -> &'a [u8] {
        while let Some(passed) = self.mark
            && let Some((first, rest)) = chunk.split_first()
        {
            self.mark = match BYTE_ORDER_MARK.get(passed) {
                Some(byte) if byte == first => Some(passed + 1),
                _ => None,
            };
            if self.mark.is_some() {
                chunk = rest;
            }
        }
        chunk
    }
}

/// Adds `chunk` to what is kept of a body, unless that is too much. What is
/// taken is the room it has, which grows by more than is needed at once.
fn keep(body: &mut Vec<u8>, chunk: &[u8], kept: &mut Option<Kept>) -> bool {
    let needed = body.len() + chunk.len();
    if needed > MAX_BODY_BYTES {
        return false;
    }
    if needed > body.capacity() {
        let room = match body.is_empty() {
            true => needed,
            false => needed.max(2 * body.capacity()).min(MAX_BODY_BYTES),
        };
        let counted = |room: usize| room.saturating_sub(UNCOUNTED_BYTES);
        let more = (counted(room) - counted(body.capacity())) as u64;
        if more > 0 && kept.as_mut().is_some_and(|kept| !kept.grow(more)) {
            return false;
        }
        body.reserve_exact(room - body.len());
    }
    body.extend_from_slice(chunk);
    true
}

fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// Keeps the first non-empty model name.
fn set_model(model: &mut Option<String>, document: &Value) {
    if model.is_none() {
        *model = document["model"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_string);
    }
}

/// A later count replaces an earlier one; an absent count keeps it.
fn set_count(count: &mut Option<u64>, value: &Value) {
    *count = value.as_u64().or(*count);
}

fn read(wire: Wire, document: &Value, usage: &mut Usage, openai_total: &mut Option<u64>) {
    match wire {
        Wire::AnthropicMessages => anthropic::read(document, usage),
        Wire::OpenAiChat => openai_chat::read(document, usage, openai_total),
        Wire::OpenAiResponses => openai_responses::read(document, usage, openai_total),
        Wire::Opaque => {}
    }
}

/// OpenAI counts the tokens read from and written to the cache inside the input
/// total, each token once; take them out.
fn set_openai_input(
    usage: &mut Usage,
    raw_total: &mut Option<u64>,
    total: &Value,
    details: &Value,
) {
    set_count(raw_total, total);
    set_count(&mut usage.cache_read, &details["cached_tokens"]);
    set_count(&mut usage.cache_write, &details["cache_write_tokens"]);
    if let Some(total) = *raw_total {
        let uncached = total
            .saturating_sub(usage.cache_read.unwrap_or(0))
            .saturating_sub(usage.cache_write.unwrap_or(0));
        usage.input = Some(uncached);
    }
}

#[cfg(test)]
mod tests;
