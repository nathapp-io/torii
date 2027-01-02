//! Incremental server-sent events splitter with bounded memory.

/// The largest event kept. A longer one is dropped whole.
const MAX_EVENT_BYTES: usize = 8_388_608;

/// Enough of a line in a dropped event to tell whether it is the blank line
/// that ends the event.
const DISCARD_KEEP: usize = 3;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Holds only the unfinished event between calls to `feed`.
#[derive(Default)]
pub struct SseSplitter {
    line: Vec<u8>,
    event: Option<String>,
    data: Option<String>,
    size: usize,
    discarding: bool,
    after_cr: bool,
}

impl SseSplitter {
    /// The events completed by `chunk`.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        for piece in chunk.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
            // CR ends a line immediately. An LF after it is part of the
            // same delimiter, even when it arrives in the next chunk.
            if self.after_cr && piece == b"\n" {
                self.after_cr = false;
                continue;
            }
            self.after_cr = piece.ends_with(b"\r");
            if let Some(event) = self.push(piece) {
                events.push(event);
            }
        }
        events
    }

    /// The event still open when the stream ends, for a provider that leaves out
    /// the blank line. It may be cut short.
    pub fn finish(mut self) -> Option<SseEvent> {
        self.feed(b"\r\r").pop()
    }

    /// Takes at most one line: `piece` has a newline only as its last byte.
    fn push(&mut self, piece: &[u8]) -> Option<SseEvent> {
        self.append(piece);
        if !matches!(piece.last(), Some(b'\n' | b'\r')) {
            return None;
        }
        if is_blank(&self.line) {
            self.line.clear();
            return self.end_event();
        }
        if !self.discarding {
            self.size += self.line.len();
            self.read_field();
        }
        self.line.clear();
        None
    }

    fn append(&mut self, piece: &[u8]) {
        if !self.discarding {
            let length = self.size + self.line.len() + piece.len();
            // The terminating blank line does not count toward the limit.
            let terminator = self.line.is_empty() && is_blank(piece);
            if length <= MAX_EVENT_BYTES || terminator {
                self.line.extend_from_slice(piece);
                return;
            }
            self.discard();
        }
        let room = DISCARD_KEEP.saturating_sub(self.line.len());
        self.line.extend(piece.iter().take(room));
    }

    fn discard(&mut self) {
        self.discarding = true;
        self.event = None;
        self.data = None;
        self.line.truncate(DISCARD_KEEP);
        self.line.shrink_to(DISCARD_KEEP);
    }

    fn end_event(&mut self) -> Option<SseEvent> {
        self.discarding = false;
        self.size = 0;
        let event = self.event.take();
        self.data.take().map(|data| SseEvent { event, data })
    }

    fn read_field(&mut self) {
        // push only calls this on a complete line with a single delimiter.
        let line = &self.line[..self.line.len() - 1];
        let text = String::from_utf8_lossy(line);
        let (field, value) = text.split_once(':').unwrap_or((&text, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_string()),
            },
            _ => {}
        }
    }
}

fn is_blank(line: &[u8]) -> bool {
    matches!(line, b"\n" | b"\r")
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(splitter.feed(&line_of(MAX_EVENT_BYTES)).is_empty());
        let events = splitter.feed(b"\r\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data.len(), MAX_EVENT_BYTES - 6);
    }

    #[test]
    fn discards_an_oversized_event_and_continues_with_the_next() {
        for terminator in ["\n", "\r\n", "\r"] {
            let mut splitter = SseSplitter::default();
            assert!(splitter.feed(&line_of(MAX_EVENT_BYTES + 1)).is_empty());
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
        assert!(splitter.line.capacity() <= 64);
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
