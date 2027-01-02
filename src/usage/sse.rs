//! Incremental server-sent events splitter with bounded memory.

use super::{Kept, UNCOUNTED_BYTES, keep};

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Holds only the unfinished event between calls to `feed`.
#[derive(Default)]
pub struct SseSplitter {
    // One allocation covers both complete fields and the partial line. Parse
    // only at dispatch so no second copy survives across chunks.
    buffer: Vec<u8>,
    partial: bool,
    discarding: bool,
    after_cr: bool,
}

impl SseSplitter {
    /// The events completed by `chunk`.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        self.dispatch(chunk, &mut None, |event| events.push(event));
        events
    }

    /// The event still open when the stream ends, for a provider that leaves out
    /// the blank line. It may be cut short.
    pub fn finish(mut self) -> Option<SseEvent> {
        self.feed(b"\r\r").pop()
    }

    /// Consume one event at a time while its buffer is charged to the reply.
    pub(super) fn dispatch(
        &mut self,
        chunk: &[u8],
        kept: &mut Option<Kept>,
        mut emit: impl FnMut(SseEvent),
    ) {
        for piece in chunk.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
            // CR ends a line immediately. An LF after it is part of the
            // same delimiter, even when it arrives in the next chunk.
            if self.after_cr && piece == b"\n" {
                self.after_cr = false;
                continue;
            }
            self.after_cr = piece.ends_with(b"\r");
            let blank = !self.partial && matches!(piece, b"\n" | b"\r");
            self.partial = !matches!(piece.last(), Some(b'\n' | b'\r'));
            if blank {
                if let Some(event) = parse(&self.buffer) {
                    emit(event);
                }
                self.discarding = false;
                self.release(kept);
            } else if !self.discarding && !keep(&mut self.buffer, piece, kept) {
                self.discarding = true;
                self.release(kept);
            }
        }
    }

    fn release(&mut self, kept: &mut Option<Kept>) {
        if self.buffer.capacity() > UNCOUNTED_BYTES {
            self.buffer = Vec::new();
        } else {
            self.buffer.clear();
        }
        if let Some(kept) = kept {
            kept.release();
        }
    }
}

fn parse(buffer: &[u8]) -> Option<SseEvent> {
    let mut event = None;
    let mut data: Option<String> = None;
    for line in buffer.split(|b| matches!(b, b'\r' | b'\n')) {
        let text = String::from_utf8_lossy(line);
        let (field, value) = text.split_once(':').unwrap_or((&text, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => event = Some(value.to_string()),
            "data" => match &mut data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => data = Some(value.to_string()),
            },
            _ => {}
        }
    }
    data.map(|data| SseEvent { event, data })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::MAX_BODY_BYTES;

    const STREAM: &str = concat!(
        ": ping\r\n\r\n",
        "event: first\r\ndata: {\"a\":\r\ndata: \"\u{20ac}\"}\r\nid: 7\r\n\r\n",
        "data:no-space\n: comment inside\ndata:  two spaces\n\n",
        "event: without-data\n\n",
        "data\n\n",
        "data: unfinished\n",
    );

    fn event(event: Option<&str>, data: &str) -> SseEvent {
        SseEvent {
            event: event.map(str::to_string),
            data: data.to_string(),
        }
    }

    fn expected() -> Vec<SseEvent> {
        vec![
            event(Some("first"), "{\"a\":\n\"\u{20ac}\"}"),
            event(None, "no-space\n two spaces"),
            event(None, ""),
        ]
    }

    #[test]
    fn regression_mixed_line_endings_across_chunks() {
        let mut splitter = SseSplitter::default();
        let got: Vec<_> = b"data: one\r\rdata: two\r\ndata: three\n\r\ndata: four\n\n"
            .iter()
            .flat_map(|b| splitter.feed(std::slice::from_ref(b)))
            .collect();
        assert_eq!(
            got,
            [
                event(None, "one"),
                event(None, "two\nthree"),
                event(None, "four")
            ]
        );
    }

    #[test]
    fn splits_events_fed_one_byte_at_a_time() {
        let mut splitter = SseSplitter::default();
        let events: Vec<SseEvent> = STREAM
            .as_bytes()
            .chunks(1)
            .flat_map(|byte| splitter.feed(byte))
            .collect();
        assert_eq!(events, SseSplitter::default().feed(STREAM.as_bytes()));
        assert_eq!(events, expected());
    }

    #[test]
    fn handles_crlf_and_multi_line_data_and_comments() {
        let mut splitter = SseSplitter::default();
        assert_eq!(splitter.feed(STREAM.as_bytes()), expected());
    }

    /// One `data:` line whose length, newline included, is `len`.
    fn line_of(len: usize) -> Vec<u8> {
        let mut line = b"data:".to_vec();
        line.resize(len - 1, b'x');
        line.push(b'\n');
        line
    }

    #[test]
    fn keeps_an_event_of_exactly_the_limit() {
        let mut splitter = SseSplitter::default();
        assert!(splitter.feed(&line_of(MAX_BODY_BYTES)).is_empty());
        let events = splitter.feed(b"\r\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data.len(), MAX_BODY_BYTES - 6);
        assert!(splitter.buffer.capacity() <= UNCOUNTED_BYTES);
    }

    #[test]
    fn discards_an_oversized_event_and_continues_with_the_next() {
        for terminator in ["\n", "\r\n", "\r"] {
            let mut splitter = SseSplitter::default();
            assert!(splitter.feed(&line_of(MAX_BODY_BYTES + 1)).is_empty());
            let rest = format!("data: tail{terminator}{terminator}data: next\n\n");
            let events: Vec<SseEvent> = rest
                .as_bytes()
                .chunks(1)
                .flat_map(|byte| splitter.feed(byte))
                .collect();
            assert_eq!(events, vec![event(None, "next")], "{terminator:?}");
        }
    }

    #[test]
    fn an_endless_line_holds_bounded_memory() {
        let mut splitter = SseSplitter::default();
        let chunk = vec![b'x'; 1024 * 1024];
        for _ in 0..20 {
            assert!(splitter.feed(&chunk).is_empty());
        }
        assert!(splitter.buffer.capacity() <= 64);
        assert_eq!(
            splitter.feed(b"\n\ndata: next\n\n"),
            vec![event(None, "next")]
        );
    }

    #[test]
    fn many_short_lines_count_toward_the_limit() {
        let mut splitter = SseSplitter::default();
        let line = line_of(1024 * 1024);
        for _ in 0..9 {
            assert!(splitter.feed(&line).is_empty());
        }
        assert_eq!(
            splitter.feed(b"\ndata: next\n\n"),
            vec![event(None, "next")]
        );
    }
}
