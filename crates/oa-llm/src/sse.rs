//! Pure, network-independent SSE line parser (WHATWG `text/event-stream`).
//!
//! Feed raw text chunks as they arrive; the parser emits complete events on
//! blank-line boundaries. Handles multi-line `data:` merging, `event:` names,
//! comment lines (`:` prefix), CRLF/LF/CR terminators and the OpenAI-style
//! `data: [DONE]` sentinel. All logic is pure functions so it can be unit
//! tested without any network.

/// One parsed SSE event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    /// `event:` field; empty string when absent (default event type).
    pub event: String,
    /// All `data:` lines joined with `\n` (no trailing newline).
    pub data: String,
}

impl SseEvent {
    /// Whether this is the OpenAI end-of-stream sentinel `data: [DONE]`.
    pub fn is_done(&self) -> bool {
        self.data.trim() == "[DONE]"
    }
}

/// Incremental SSE parser: push text chunks, pop complete events.
#[derive(Clone, Debug, Default)]
pub struct SseParser {
    buf: String,
    event: String,
    data: Vec<String>,
    ready: VecDeque<SseEvent>,
    done_seen: bool,
}

use std::collections::VecDeque;

impl SseParser {
    /// A fresh, empty parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the `[DONE]` sentinel has been observed.
    pub fn done_seen(&self) -> bool {
        self.done_seen
    }

    /// Append a raw text chunk (may split lines or events arbitrarily).
    pub fn push_str(&mut self, chunk: &str) {
        if self.done_seen {
            return;
        }
        self.buf.push_str(chunk);
        self.drain_lines();
    }

    /// Pop the next complete event, if any.
    pub fn next_event(&mut self) -> Option<SseEvent> {
        self.drain_lines();
        self.ready.pop_front()
    }

    /// Drain all currently available events.
    pub fn drain(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        while let Some(ev) = self.next_event() {
            out.push(ev);
        }
        out
    }

    /// Flush any pending (not yet blank-line-terminated) event. Providers
    /// sometimes close the stream without a trailing blank line.
    pub fn finish(&mut self) {
        if !self.done_seen && !self.data.is_empty() {
            let ev = SseEvent {
                event: std::mem::take(&mut self.event),
                data: self.data.join("\n"),
            };
            self.data.clear();
            if ev.is_done() {
                self.done_seen = true;
            }
            self.ready.push_back(ev);
        }
    }

    fn drain_lines(&mut self) {
        if self.done_seen {
            self.buf.clear();
            return;
        }
        while let Some((len, term)) = find_line_end(&self.buf) {
            let line: String = self.buf.drain(..len).collect();
            self.buf.drain(..term);
            self.handle_line(line.trim_end_matches('\r'));
            if self.done_seen {
                self.buf.clear();
                return;
            }
        }
    }

    fn handle_line(&mut self, line: &str) {
        if line.is_empty() {
            // Dispatch boundary.
            if !self.data.is_empty() {
                let ev = SseEvent {
                    event: std::mem::take(&mut self.event),
                    data: self.data.join("\n"),
                };
                self.data.clear();
                if ev.is_done() {
                    self.done_seen = true;
                }
                self.ready.push_back(ev);
            } else {
                self.event.clear();
            }
            return;
        }
        if line.starts_with(':') {
            return; // comment / keep-alive
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = value.to_string(),
            "data" => self.data.push(value.to_string()),
            // `id` and `retry` are irrelevant for chat streaming.
            _ => {}
        }
    }
}

/// Find the first line terminator; returns (line_len, terminator_len).
fn find_line_end(buf: &str) -> Option<(usize, usize)> {
    let bytes = buf.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => return Some((i, 1)),
            b'\r' => {
                // A `\r` at the very end may be the first half of a `\r\n` split across network
                // chunks: wait for the next byte, or the `\n` would read as an empty line and end
                // the event early.
                if i + 1 == bytes.len() {
                    return None;
                }
                if bytes[i + 1] == b'\n' {
                    return Some((i, 2));
                }
                return Some((i, 1));
            }
            _ => i += 1,
        }
    }
    None
}

/// One-shot helper: parse a whole text blob into events (used by tests).
pub fn parse_all(text: &str) -> Vec<SseEvent> {
    let mut p = SseParser::new();
    p.push_str(text);
    p.finish();
    p.drain()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crlf_split_across_chunks_does_not_end_the_event_early() {
        let mut p = SseParser::new();
        p.push_str("data: a\r");
        p.push_str("\ndata: b\r\n\r\n");
        let evs = p.drain();
        assert_eq!(evs.len(), 1, "{evs:?}");
        assert_eq!(evs[0].data, "a\nb");
    }

    #[test]
    fn single_data_event() {
        let evs = parse_all("data: hello\n\n");
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].data, "hello");
        assert_eq!(evs[0].event, "");
    }

    #[test]
    fn multiline_data_joined_with_newline() {
        let evs = parse_all("data: line1\ndata: line2\ndata: line3\n\n");
        assert_eq!(evs[0].data, "line1\nline2\nline3");
    }

    #[test]
    fn comment_lines_ignored() {
        let evs = parse_all(": keep-alive\ndata: x\n\n: ping\n\ndata: y\n\n");
        assert_eq!(
            evs.iter().map(|e| e.data.as_str()).collect::<Vec<_>>(),
            vec!["x", "y"]
        );
    }

    #[test]
    fn event_field_captured() {
        let evs = parse_all("event: message_start\ndata: {}\n\n");
        assert_eq!(evs[0].event, "message_start");
    }

    #[test]
    fn done_sentinel_detected() {
        let evs = parse_all("data: a\n\ndata: [DONE]\n\n");
        assert_eq!(evs.len(), 2);
        assert!(evs[1].is_done());
    }

    #[test]
    fn crlf_and_cr_terminators() {
        let evs = parse_all("data: a\r\n\r\ndata: b\r\r");
        assert_eq!(evs.len(), 2);
    }

    #[test]
    fn chunked_feed_splits_mid_line() {
        let mut p = SseParser::new();
        p.push_str("data: hel");
        assert!(p.drain().is_empty());
        p.push_str("lo\n");
        assert!(p.drain().is_empty());
        p.push_str("\n");
        let evs = p.drain();
        assert_eq!(evs[0].data, "hello");
    }

    #[test]
    fn colon_without_space() {
        let evs = parse_all("data:{\"k\":1}\n\n");
        assert_eq!(evs[0].data, "{\"k\":1}");
    }

    #[test]
    fn events_after_done_are_dropped() {
        let evs = parse_all("data: [DONE]\n\ndata: late\n\n");
        assert_eq!(evs.len(), 1);
        assert!(evs[0].is_done());
    }
}
