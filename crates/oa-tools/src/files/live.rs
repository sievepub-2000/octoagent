//! Changing the text of an editor window in front of the user, live: the change is typed into the
//! window at the agent's pace (`oa_typing`), each piece as one step of the editor's own undo, while
//! the user keeps their own caret and may type elsewhere in the same document at the same time.
//!
//! Each operation of `editor.edit` ([`TextOp`], the vocabulary of `text.edit`) is worked out on
//! the text as it is at that moment and becomes one change: the old part is selected for a moment
//! (the user sees what goes), removed, and the new part is typed. Before every typed piece the
//! text is read again; when the user has changed it, the agent waits until they pause, finds its
//! place again by the text around it and carries on — or stops, when that place is gone.

use oa_agent::TextWindow;
use oa_office::{Progress, ProgressSink, RunControl, WriteMode};
use serde::Serialize;

use super::text::{self, TextDoc, TextOp};

/// How long the part to be replaced stays selected before it goes, so the user sees it.
const SHOW_SELECTION_MS: u64 = 350;
/// The user counts as done typing after this long without a change.
const QUIET_MS: u64 = 700;
/// Most time spent waiting for the user to pause, per piece.
const MAX_WAIT_MS: u64 = 20_000;
/// Characters before the change used to find the place again.
const ANCHOR: usize = 24;

/// What [`edit_live`] did.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LiveReport {
    #[serde(skip)]
    pub before: String,
    #[serde(skip)]
    pub after: String,
    pub changes: Vec<text::Change>,
    pub typed_chars: usize,
    /// The user's own edits the agent waited for and worked around.
    pub user_edits_seen: usize,
    pub cancelled: bool,
}

/// The part of `old` that `new` changes: start, characters removed, text inserted.
pub fn hunk(old: &str, new: &str) -> (usize, usize, String) {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let max_suffix = a.len().min(b.len()) - prefix;
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(max_suffix)
        .take_while(|(x, y)| x == y)
        .count();
    let removed = a.len() - prefix - suffix;
    let inserted: String = b[prefix..b.len() - suffix].iter().collect();
    (prefix, removed, inserted)
}

fn as_doc(text: &str) -> TextDoc {
    let final_newline = text.ends_with('\n');
    let body = text.strip_suffix('\n').unwrap_or(text);
    TextDoc {
        encoding: text::Encoding::Utf8,
        eol: "\n",
        lines: if body.is_empty() && !final_newline {
            Vec::new()
        } else {
            body.split('\n').map(str::to_owned).collect()
        },
        final_newline,
    }
}

/// Where `needle` now is in `hay` (character offset of its start), the occurrence nearest to
/// `near`.
fn find_near(hay: &str, needle: &str, near: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(near.min(hay.chars().count()));
    }
    hay.match_indices(needle)
        .map(|(byte, _)| hay[..byte].chars().count())
        .min_by_key(|&at| at.abs_diff(near))
}

/// The pieces `text` is typed in, with the pause after each.
fn pieces(text: &str, mode: &WriteMode) -> Vec<(String, u64)> {
    match mode {
        WriteMode::Typed(p) if text.chars().count() <= p.instant_threshold => {
            let seed = text.len() as u64 ^ 0x9E37_79B9_7F4A_7C15;
            oa_typing::plan(text, p, seed)
                .into_iter()
                .map(|c| (c.text, u64::from(c.delay_ms)))
                .collect()
        }
        // Long text, or instant mode: line by line, so the user still sees it arrive.
        _ => text.split_inclusive('\n').map(|l| (l.to_owned(), 15)).collect(),
    }
}

struct Live<'a> {
    w: &'a dyn TextWindow,
    control: &'a RunControl,
    progress: &'a ProgressSink,
    sleep: &'a dyn Fn(u64),
    mode: &'a WriteMode,
    typed: usize,
    total: usize,
    user_edits: usize,
}

impl Live<'_> {
    fn wait_while_paused(&self) {
        let mut told = false;
        while self.control.is_paused() {
            if !told {
                (self.progress)(Progress::PausedByUser);
                told = true;
            }
            (self.sleep)(40);
        }
    }

    /// Wait until the user stops changing the text; the text then.
    fn settle(&mut self, mut seen: String) -> Result<String, String> {
        self.user_edits += 1;
        let mut waited = 0;
        loop {
            (self.sleep)(QUIET_MS);
            waited += QUIET_MS;
            let now = self.w.text()?;
            if now == seen || waited >= MAX_WAIT_MS {
                return Ok(now);
            }
            seen = now;
        }
    }

    /// Make one change live: remove `removed` characters at `start`, type `insert` there.
    /// Returns false when cancelled.
    fn apply_hunk(
        &mut self,
        current: &str,
        start: usize,
        removed: usize,
        insert: &str,
        show: bool,
    ) -> Result<bool, String> {
        let chars: Vec<char> = current.chars().collect();
        let anchor: String = chars[start.saturating_sub(ANCHOR)..start].iter().collect();
        // Where the user is: their selection, kept in step with the change.
        let mut user = self
            .w
            .selection()
            .filter(|&(a, b)| (a, b) != (start, start + removed));
        let mut start = start;
        if removed > 0 {
            self.w.select(start, start + removed)?;
            self.w.scroll_to_caret();
            if show {
                (self.sleep)(SHOW_SELECTION_MS);
                // The user may have clicked or typed while the part was shown: select it again,
                // where it is now, right before removing it.
                let now = self.w.text()?;
                if now != current {
                    let settled = self.settle(now)?;
                    start = rebase(current, &settled, start)
                        .filter(|&s| rebase(current, &settled, start + removed) == Some(s + removed))
                        .ok_or_else(|| {
                            "the user changed the text the agent was about to replace; stopped there"
                                .to_owned()
                        })?;
                }
                self.w.select(start, start + removed)?;
            }
            self.w.replace_selection("")?;
            user = user.map(|(a, b)| {
                (
                    shift_after_removal(a, start, removed),
                    shift_after_removal(b, start, removed),
                )
            });
        }
        let mut text = self.w.text()?;
        let mut pos = start;
        let mut written = String::new();
        let mut scrolled = removed > 0;
        for (piece, delay) in pieces(insert, self.mode) {
            self.wait_while_paused();
            if self.control.is_cancelled() {
                return Ok(false);
            }
            let now = self.w.text()?;
            if now != text {
                // The user changed the text: wait for them to pause, then find our place again.
                let settled = self.settle(now)?;
                pos = rebase(&text, &settled, pos)
                    .or_else(|| {
                        // Their change touched our place: look for what we wrote, by the text
                        // just before it.
                        let needle = format!("{}{written}", tail(&anchor, 8));
                        let near = pos.saturating_sub(needle.chars().count());
                        find_near(&settled, &needle, near).map(|at| at + needle.chars().count())
                    })
                    .ok_or_else(|| {
                        "the text where the agent was writing was changed by the user; stopped there"
                            .to_owned()
                    })?;
                user = self.w.selection();
                text = settled;
            }
            self.w.select(pos, pos)?;
            if !scrolled {
                self.w.scroll_to_caret();
                scrolled = true;
            }
            self.w.replace_selection(&piece)?;
            let n = piece.chars().count();
            // The user's caret after our insertion moves along with the text.
            user = user.map(|(a, b)| (if a >= pos { a + n } else { a }, if b >= pos { b + n } else { b }));
            if let Some((a, b)) = user {
                self.w.select(a, b)?;
            }
            pos += n;
            written.push_str(&piece);
            self.typed += n;
            (self.progress)(Progress::Typing {
                done_chars: u32::try_from(self.typed).unwrap_or(u32::MAX),
                total_chars: u32::try_from(self.total).unwrap_or(u32::MAX),
            });
            // What the text is now, as far as the agent knows; anything else is the user.
            let mut model: Vec<char> = text.chars().collect();
            let at = pos - n;
            model.splice(at..at, piece.chars());
            text = model.into_iter().collect();
            (self.sleep)(delay);
        }
        Ok(true)
    }
}

/// Where offset `pos` of `was` is in `now`, when the one change between them (the user's) lies
/// wholly before or after it; `None` when it covers `pos`.
fn rebase(was: &str, now: &str, pos: usize) -> Option<usize> {
    let (start, removed, inserted) = hunk(was, now);
    let added = inserted.chars().count();
    if start + removed <= pos {
        // Before our place (an insertion right at it counts as before): we move along.
        Some(pos - removed + added)
    } else if start >= pos {
        Some(pos)
    } else {
        None
    }
}

/// The last `n` characters of `s`.
fn tail(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

fn shift_after_removal(at: usize, start: usize, removed: usize) -> usize {
    if at <= start {
        at
    } else if at >= start + removed {
        at - removed
    } else {
        start
    }
}

/// Apply `ops` to the text of `w`, live. `sleep` waits that many milliseconds (a real sleep;
/// tests pass a no-op). Each operation is worked out on the text as it is when its turn comes.
pub fn edit_live(
    w: &dyn TextWindow,
    ops: &[TextOp],
    markdown: bool,
    mode: &WriteMode,
    control: &RunControl,
    progress: &ProgressSink,
    sleep: &dyn Fn(u64),
) -> Result<LiveReport, String> {
    let before = w.text()?;
    // Check every operation against the text first: a bad one is refused before anything moves.
    let (_, preview) = text::apply(&as_doc(&before), ops, markdown)?;
    let total = preview.iter().map(|c| c.after.chars().count()).sum();
    let mut live = Live {
        w,
        control,
        progress,
        sleep,
        mode,
        typed: 0,
        total,
        user_edits: 0,
    };
    let show = matches!(mode, WriteMode::Typed(_));
    let mut changes = Vec::new();
    let mut cancelled = false;
    for (i, op) in ops.iter().enumerate() {
        let current = w.text()?;
        let (next, mut change) = text::apply(&as_doc(&current), std::slice::from_ref(op), markdown)
            .map_err(|e| format!("operation {}: {e}", i + 1))?;
        let (start, removed, insert) = hunk(&current, &next.text());
        if !live.apply_hunk(&current, start, removed, &insert, show)? {
            cancelled = true;
            break;
        }
        changes.append(&mut change);
    }
    Ok(LiveReport {
        before,
        after: w.text()?,
        changes,
        typed_chars: live.typed,
        user_edits_seen: live.user_edits,
        cancelled,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// An editor in memory: text, selection, and a hook that plays the user typing.
    #[derive(Clone, Default)]
    pub(crate) struct FakeEditor {
        pub(crate) text: Arc<Mutex<Vec<char>>>,
        pub(crate) sel: Arc<Mutex<(usize, usize)>>,
        /// (after this many replace calls, insert this text at this offset) — the user typing.
        pub(crate) user: Arc<Mutex<Option<(usize, usize, String)>>>,
        pub(crate) calls: Arc<Mutex<usize>>,
    }

    impl FakeEditor {
        pub(crate) fn new(text: &str) -> Self {
            let e = Self::default();
            *e.text.lock().unwrap() = text.chars().collect();
            e
        }
        pub(crate) fn get(&self) -> String {
            self.text.lock().unwrap().iter().collect()
        }
    }

    impl TextWindow for FakeEditor {
        fn window_id(&self) -> u64 {
            7
        }
        fn title(&self) -> String {
            "notes.md - Notepad".into()
        }
        fn text(&self) -> Result<String, String> {
            Ok(self.get())
        }
        fn selection(&self) -> Option<(usize, usize)> {
            Some(*self.sel.lock().unwrap())
        }
        fn select(&self, start: usize, end: usize) -> Result<(), String> {
            *self.sel.lock().unwrap() = (start, end);
            Ok(())
        }
        fn replace_selection(&self, s: &str) -> Result<(), String> {
            let (a, b) = *self.sel.lock().unwrap();
            let mut t = self.text.lock().unwrap();
            t.splice(a..b, s.chars());
            *self.sel.lock().unwrap() = (a + s.chars().count(), a + s.chars().count());
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            let mut user = self.user.lock().unwrap();
            if let Some((after, at, typed)) = user.clone()
                && *calls == after
            {
                t.splice(at..at, typed.chars());
                *user = None;
            }
            Ok(())
        }
        fn scroll_to_caret(&self) {}
    }

    fn typed() -> WriteMode {
        WriteMode::Typed(oa_typing::profile_of(
            &oa_core::settings::TypingSettings::default(),
        ))
    }

    fn run(e: &FakeEditor, ops: &[TextOp], md: bool) -> Result<LiveReport, String> {
        let progress: ProgressSink = Arc::new(|_| {});
        edit_live(e, ops, md, &typed(), &RunControl::default(), &progress, &|_| {})
    }

    #[test]
    fn hunks_are_the_changed_middle() {
        assert_eq!(hunk("abcdef", "abXYef"), (2, 2, "XY".into()));
        assert_eq!(hunk("abc", "abc"), (3, 0, String::new()));
        assert_eq!(hunk("", "new"), (0, 0, "new".into()));
        assert_eq!(hunk("aaa", "aa"), (2, 1, String::new()));
        assert_eq!(hunk("第一行\n第二行", "第一行\n第2行"), (5, 1, "2".into()));
    }

    #[test]
    fn operations_are_typed_into_the_window_and_the_users_caret_stays() {
        let e = FakeEditor::new("# Plan\n\n## Budget\nold\n\n## Team\nAnn\n");
        *e.sel.lock().unwrap() = (1, 1); // the user's caret in the title
        let report = run(
            &e,
            &[
                TextOp::ReplaceSection {
                    heading: "Budget".into(),
                    text: "Total: 120".into(),
                    with_heading: false,
                },
                TextOp::Append { text: "Bob".into() },
            ],
            true,
        )
        .expect("live");
        assert_eq!(e.get(), "# Plan\n\n## Budget\nTotal: 120\n\n## Team\nAnn\nBob\n");
        assert_eq!(report.after, e.get());
        assert_eq!(*e.sel.lock().unwrap(), (1, 1), "the user's caret did not move");
        assert!(report.typed_chars >= "Total: 120".len());
        assert!(!report.cancelled);
    }

    #[test]
    fn the_user_typing_meanwhile_is_kept_and_worked_around() {
        let e = FakeEditor::new("intro\nend\n");
        // After the agent's second piece, the user types at the very start.
        *e.user.lock().unwrap() = Some((2, 0, "USER ".into()));
        let long = "a sentence the agent types piece by piece";
        let report = run(
            &e,
            &[TextOp::InsertLines {
                after: 1,
                text: long.into(),
            }],
            false,
        )
        .expect("live");
        assert_eq!(e.get(), format!("USER intro\n{long}\nend\n"));
        assert_eq!(report.user_edits_seen, 1);
    }

    #[test]
    fn the_users_change_moves_the_agents_place_only_when_it_is_before_it() {
        assert_eq!(rebase("abcdef", "XXabcdef", 3), Some(5), "typed before");
        assert_eq!(rebase("abcdef", "abcdefYY", 3), Some(3), "typed after");
        assert_eq!(rebase("abcdef", "abef", 4), Some(2), "deleted before");
        assert_eq!(rebase("abcdef", "abZef", 3), None, "changed across our place");
        // The real case of the live Notepad test: the user types into the first line while the
        // agent writes on line three.
        let was = "计划\n预算：\n总计";
        let now = "计【用户】划\n预算：\n总计";
        assert_eq!(rebase(was, now, 9), Some(13));
    }

    #[test]
    fn a_bad_operation_changes_nothing() {
        let e = FakeEditor::new("one\n");
        assert!(
            run(
                &e,
                &[
                    TextOp::Append { text: "x".into() },
                    TextOp::DeleteLines { from: 5, to: 6 }
                ],
                false
            )
            .is_err()
        );
        assert_eq!(e.get(), "one\n");
    }

    #[test]
    fn cancelling_stops_between_pieces() {
        let e = FakeEditor::new("");
        let control = RunControl::default();
        control.cancel();
        let progress: ProgressSink = Arc::new(|_| {});
        let r = edit_live(
            &e,
            &[TextOp::Append { text: "hello".into() }],
            false,
            &typed(),
            &control,
            &progress,
            &|_| {},
        )
        .expect("live");
        assert!(r.cancelled);
        assert_eq!(e.get(), "");
    }
}
