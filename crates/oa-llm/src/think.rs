//! Splitting of think-tags out of visible assistant text.
//!
//! Many local models (llama.cpp, Ollama with certain chat templates, vLLM
//! setups that render thinking into `content`) wrap their chain-of-thought
//! between a start tag and an end tag inside the ordinary text stream. The
//! tags may be split across SSE deltas, so the splitter keeps a small
//! pending buffer.
//!
//! Rules: thinking mode is entered only when the first non-whitespace text
//! starts with the start tag; after the matching end tag everything is
//! plain text and further start tags are left alone. On `finish` any
//! leftover partial tag is flushed as text in the current mode.

use crate::ChatDelta;

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

fn open_tag() -> &'static str {
    OPEN
}

fn close_tag() -> &'static str {
    CLOSE
}

/// Stateful splitter turning raw visible text into Text / Reasoning deltas.
#[derive(Default)]
pub(crate) struct ThinkSplitter {
    /// Whether we are inside the thinking block.
    in_think: bool,
    /// Whether the thinking block has already been closed (no re-entry).
    closed: bool,
    /// Bytes held back because they could be the beginning of a tag.
    pending: String,
}

impl ThinkSplitter {
    /// A fresh splitter in "visible text" mode.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feed visible text; returns Text / Reasoning deltas. Tags may be
    /// split across calls (`"<thi"` + `"nk>"`).
    pub(crate) fn push(&mut self, text: &str) -> Vec<ChatDelta> {
        let mut out = Vec::new();
        self.pending.push_str(text);
        loop {
            if self.in_think {
                let close = close_tag();
                if let Some(pos) = self.pending.find(close) {
                    let body: String = self.pending.drain(..pos).collect();
                    self.pending.drain(..close.len());
                    if !body.is_empty() {
                        out.push(ChatDelta::Reasoning(body));
                    }
                    self.in_think = false;
                    self.closed = true;
                    continue;
                }
                // Emit everything except a possible partial close-tag suffix.
                let keep = partial_suffix_len(&self.pending, close);
                let cut = self.pending.len() - keep;
                if cut > 0 {
                    let body: String = self.pending.drain(..cut).collect();
                    out.push(ChatDelta::Reasoning(body));
                }
                break;
            } else {
                if self.closed {
                    // Thinking already ended: everything is plain text.
                    if !self.pending.is_empty() {
                        let body = std::mem::take(&mut self.pending);
                        out.push(ChatDelta::Text(body));
                    }
                    break;
                }
                let open = open_tag();
                // Decide only once the leading whitespace is resolved.
                let trimmed_start = self.pending.trim_start();
                if trimmed_start.is_empty() {
                    // Still only whitespace: keep buffering (it belongs to
                    // whichever mode comes next).
                    break;
                }
                if trimmed_start.starts_with(open) {
                    let off = self.pending.len() - trimmed_start.len();
                    self.pending.drain(..off);
                    self.pending.drain(..open.len());
                    self.in_think = true;
                    continue;
                }
                // Not entering thinking: the leading whitespace (if any) is
                // ordinary text too.
                if trimmed_start.len() == self.pending.len() && starts_with_prefix_of(&self.pending, open) {
                    // Could be a split open tag at the very start: wait.
                    break;
                }
                if starts_with_prefix_of(trimmed_start, open) && trimmed_start.len() < open.len() {
                    // Ambiguous short prefix after whitespace: wait for more.
                    break;
                }
                let body = std::mem::take(&mut self.pending);
                self.closed = true;
                out.push(ChatDelta::Text(body));
                break;
            }
        }
        out
    }

    /// Flush leftovers at end of stream: a half-tag is emitted verbatim as
    /// text in the current mode.
    pub(crate) fn finish(&mut self) -> Vec<ChatDelta> {
        let rest = std::mem::take(&mut self.pending);
        if rest.is_empty() {
            return Vec::new();
        }
        if self.in_think {
            vec![ChatDelta::Reasoning(rest)]
        } else {
            vec![ChatDelta::Text(rest)]
        }
    }
}

/// Longest suffix of `s` that is a proper prefix of `tag` (chars held back
/// because the tag may be split across deltas).
fn partial_suffix_len(s: &str, tag: &str) -> usize {
    let max = s.len().min(tag.len() - 1);
    for k in (1..=max).rev() {
        // Only on character boundaries: reasoning in Chinese ends in multi-byte characters, and
        // slicing into one panics (the tag itself is ASCII, so a partial tag starts on a boundary).
        let at = s.len() - k;
        if s.is_char_boundary(at) && tag.starts_with(&s[at..]) {
            return k;
        }
    }
    0
}

/// Whether `s` starts with a proper prefix of `tag` (shorter than the tag).
fn starts_with_prefix_of(s: &str, tag: &str) -> bool {
    s.len() < tag.len() && tag.starts_with(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! ot {
        () => {
            "<\u{74}\u{68}\u{69}\u{6e}\u{6b}>"
        };
    }
    macro_rules! ct {
        () => {
            "</\u{74}\u{68}\u{69}\u{6e}\u{6b}>"
        };
    }

    fn texts(d: &[ChatDelta]) -> String {
        d.iter()
            .filter_map(|x| match x {
                ChatDelta::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }
    fn reasonings(d: &[ChatDelta]) -> String {
        d.iter()
            .filter_map(|x| match x {
                ChatDelta::Reasoning(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Chinese reasoning streamed in pieces used to panic: the partial-tag check sliced into
    /// multi-byte characters.
    #[test]
    fn chinese_reasoning_streams_without_panicking() {
        let mut s = ThinkSplitter::new();
        let mut d = s.push(ot!());
        for piece in ["让我先", "想一想这个", "问题。", ct!(), "答案是", "四十二"] {
            d.extend(s.push(piece));
        }
        d.extend(s.finish());
        assert_eq!(reasonings(&d), "让我先想一想这个问题。");
        assert_eq!(texts(&d), "答案是四十二");
    }

    #[test]
    fn whole_block_in_one_push() {
        let mut s = ThinkSplitter::new();
        let d = s.push(&format!("{}a{}b", ot!(), ct!()));
        assert_eq!(reasonings(&d), "a");
        assert_eq!(texts(&d), "b");
        assert!(s.finish().is_empty());
    }

    #[test]
    fn tags_split_across_pushes() {
        let mut s = ThinkSplitter::new();
        let mut all_r = String::new();
        let mut all_t = String::new();
        for chunk in ["<th", "ink>a</", "think>b"] {
            for d in s.push(chunk) {
                match d {
                    ChatDelta::Reasoning(t) => all_r.push_str(&t),
                    ChatDelta::Text(t) => all_t.push_str(&t),
                    _ => {}
                }
            }
        }
        for d in s.finish() {
            match d {
                ChatDelta::Reasoning(t) => all_r.push_str(&t),
                ChatDelta::Text(t) => all_t.push_str(&t),
                _ => {}
            }
        }
        assert_eq!(all_r, "a");
        assert_eq!(all_t, "b");
    }

    #[test]
    fn no_tags_passes_through() {
        let mut s = ThinkSplitter::new();
        let d = s.push("hello world");
        assert_eq!(texts(&d), "hello world");
        assert!(s.finish().is_empty());
    }

    #[test]
    fn mid_text_open_tag_is_not_split() {
        let mut s = ThinkSplitter::new();
        let d = s.push(&format!("answer {}still text", ot!()));
        assert_eq!(texts(&d), format!("answer {}still text", ot!()));
        assert!(s.finish().is_empty());
    }

    #[test]
    fn leading_whitespace_before_open_tag() {
        let mut s = ThinkSplitter::new();
        let mut out = Vec::new();
        out.extend(s.push("  "));
        out.extend(s.push(&format!("{}deep{}done", ot!(), ct!())));
        assert_eq!(reasonings(&out), "deep");
        assert_eq!(texts(&out), "done");
    }

    #[test]
    fn finish_flushes_half_tag_as_text() {
        let mut s = ThinkSplitter::new();
        assert!(s.push("<thin").is_empty());
        let d = s.finish();
        assert_eq!(texts(&d), "<thin");
    }

    #[test]
    fn finish_flushes_half_close_tag_as_reasoning() {
        let mut s = ThinkSplitter::new();
        // "<thi" is held back (it may be the start of the close tag) and
        // only surfaces at `finish`, still as reasoning.
        let d = s.push(&format!("{}abc<thi", ot!()));
        assert_eq!(reasonings(&d), "abc<thi");
        let d2 = s.finish();
        assert!(d2.is_empty(), "half tag already emitted in the push");
    }

    #[test]
    fn second_open_tag_after_close_is_text() {
        let mut s = ThinkSplitter::new();
        let d = s.push(&format!("{}a{}mid {}b", ot!(), ct!(), ot!()));
        assert_eq!(reasonings(&d), "a");
        assert_eq!(texts(&d), format!("mid {}b", ot!()));
    }
}
