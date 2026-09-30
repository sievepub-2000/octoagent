//! Live writing into the docked window (§9.2 keyboard channel, §9.4 interruption).
//!
//! Two layers, so the part worth testing has no Win32 in it:
//! * [`WriteSession`] — the sequencer. Given a plan and a clock it decides, beat by beat, what to
//!   write next; it knows nothing about windows, timers or input hooks.
//! * [`Writer`] — the driver. It beats at ~60 Hz on the UI thread, hands the text to
//!   `Input::type_text`, installs the low-level hook that pauses the session when the user starts
//!   editing, and reports progress so the step card can show it.
//!
//! One beat can carry several planned chunks: Office and every other editor repaint at roughly
//! 60 Hz, so at high speeds sending a few characters per beat looks continuous while keeping the
//! number of `SendInput` calls sane (§9.3 "frame alignment").

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oa_core::{StepId, WindowId};
use oa_platform::{Input, UserActivity, WindowSystem};
use oa_typing::Chunk;

/// Beat period: one frame at 60 Hz. Also the worst-case latency of "pause when the user types",
/// comfortably inside the 50 ms the spec asks for (§9.4).
pub const BEAT_MS: u64 = 16;
/// How long after a resume the focus is not judged (the activation is posted, not immediate).
const FOCUS_GRACE_MS: u64 = 700;

/// Where a session is in its life cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Running,
    /// The user touched the document; waiting for "continue" or "stop".
    Paused,
    /// Everything was written.
    Done,
    /// Cancelled by the user.
    Stopped,
}

/// What the driver should do for this beat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Beat {
    /// Nothing due yet (or waiting for an IME composition to finish).
    Idle,
    /// Write this text, then report progress.
    Write(String),
    /// The session just moved to [`SessionState::Paused`].
    Paused,
    /// The session is over — stop beating.
    Ended,
}

/// Sequencer over a typing plan: pure, clock-driven, unit-testable.
pub struct WriteSession {
    chunks: Vec<Chunk>,
    /// Next chunk to write.
    idx: usize,
    /// Characters written so far, and in total.
    typed: usize,
    total: usize,
    /// Clock reading at which the next chunk becomes due.
    due_ms: u64,
    state: SessionState,
    /// `(idx, typed, due_ms)` before the last `Write` beat, so a write that did not land can be
    /// taken back (see [`WriteSession::unwrite`]).
    before_last: Option<(usize, usize, u64)>,
}

impl WriteSession {
    /// New session over `chunks`, with the first chunk due at `now_ms`.
    pub fn new(chunks: Vec<Chunk>, now_ms: u64) -> WriteSession {
        let total = chunks.iter().map(|c| c.text.chars().count()).sum();
        let state = if chunks.is_empty() {
            SessionState::Done
        } else {
            SessionState::Running
        };
        WriteSession {
            chunks,
            idx: 0,
            typed: 0,
            total,
            due_ms: now_ms,
            state,
            before_last: None,
        }
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    /// Characters written so far.
    pub fn typed(&self) -> usize {
        self.typed
    }

    /// Characters in the whole plan.
    pub fn total(&self) -> usize {
        self.total
    }

    /// True once nothing more will be written.
    pub fn finished(&self) -> bool {
        matches!(self.state, SessionState::Done | SessionState::Stopped)
    }

    /// Advance the session.
    ///
    /// `interrupted` = the user pressed a key or clicked in the target window since the last beat;
    /// `ime_composing` = an IME composition is open, so injecting now would corrupt it (§9.4).
    pub fn beat(&mut self, now_ms: u64, interrupted: bool, ime_composing: bool) -> Beat {
        match self.state {
            SessionState::Done | SessionState::Stopped => return Beat::Ended,
            SessionState::Paused => return Beat::Idle,
            SessionState::Running => {}
        }
        if interrupted {
            self.state = SessionState::Paused;
            return Beat::Paused;
        }
        if ime_composing {
            // Do not inject into a half-composed word; the delay is made up on the next beat.
            self.due_ms = self.due_ms.max(now_ms);
            return Beat::Idle;
        }
        let before = (self.idx, self.typed, self.due_ms);
        let mut out = String::new();
        while self.idx < self.chunks.len() && self.due_ms <= now_ms {
            let chunk = &self.chunks[self.idx];
            out.push_str(&chunk.text);
            self.due_ms = self.due_ms.saturating_add(u64::from(chunk.delay_ms));
            self.idx += 1;
        }
        if out.is_empty() {
            return Beat::Idle;
        }
        self.typed += out.chars().count();
        self.before_last = Some(before);
        if self.idx >= self.chunks.len() {
            self.state = SessionState::Done;
        }
        Beat::Write(out)
    }

    /// The last `Write` beat did not reach the document (typing failed): take its progress back,
    /// so `typed()` counts only what landed and what is left still includes it.
    pub fn unwrite(&mut self) {
        if let Some((idx, typed, due_ms)) = self.before_last.take() {
            self.idx = idx;
            self.typed = typed;
            self.due_ms = due_ms;
            if self.state == SessionState::Done {
                self.state = SessionState::Running;
            }
        }
    }

    /// Hold the session without cancelling it (the step card's "pause" button).
    pub fn pause(&mut self) {
        if self.state == SessionState::Running {
            self.state = SessionState::Paused;
        }
    }

    /// Continue after a pause; the next chunk is due immediately.
    pub fn resume(&mut self, now_ms: u64) {
        if self.state == SessionState::Paused {
            self.state = SessionState::Running;
            self.due_ms = now_ms;
        }
    }

    /// Give up on the rest of the plan.
    pub fn stop(&mut self) {
        if !self.finished() {
            self.state = SessionState::Stopped;
        }
    }

    /// Text that was not written (used when the agent replans the remainder, §9.4).
    pub fn remaining(&self) -> String {
        self.chunks[self.idx.min(self.chunks.len())..]
            .iter()
            .map(|c| c.text.as_str())
            .collect()
    }
}

/// What the driver reports back to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Characters written / total.
    Typed { done: usize, total: usize },
    /// The user started editing; the session waits.
    Paused,
    /// Writing continues after a pause.
    Resumed,
    /// Finished (`ok = false` when it was stopped or failed).
    Finished {
        ok: bool,
        written: usize,
        error: Option<String>,
    },
}

/// Drives one [`WriteSession`] against a real window.
pub struct Writer {
    input: Arc<dyn Input>,
    /// Used to check that the target still has the focus we are typing into.
    windows: Arc<dyn WindowSystem>,
    target: WindowId,
    step: StepId,
    session: RefCell<WriteSession>,
    /// Set by the input hook thread, cleared by the beat that acts on it.
    touched: Arc<AtomicBool>,
    /// Keeps the low-level hook installed for the duration of the session.
    watch: RefCell<Option<oa_platform::WatchHandle>>,
    /// Keeps the beat timer alive.
    timer: RefCell<Option<slint::Timer>>,
    started: std::time::Instant,
    report: Box<dyn Fn(Progress)>,
    /// Counts beats that produced nothing, only to keep the log readable.
    idle_beats: Cell<u32>,
    /// Until this session time the focus is not judged: bringing the document to the front is only
    /// *posted* to Windows, so right after a resume the panel may still be in front for a moment.
    focus_grace_until_ms: Cell<u64>,
}

/// Everything one writing session needs to start.
pub struct WriteJob {
    pub input: Arc<dyn Input>,
    pub windows: Arc<dyn WindowSystem>,
    /// Window to type into.
    pub target: WindowId,
    /// Process whose windows the pause hook watches — the user editing some unrelated
    /// application must not pause the session.
    pub target_pid: u32,
    /// Step card this session reports to.
    pub step: StepId,
    pub chunks: Vec<Chunk>,
    pub pause_on_user_input: bool,
}

impl Writer {
    /// Start writing the planned chunks into the job's target window.
    pub fn start(job: WriteJob, report: Box<dyn Fn(Progress)>) -> Rc<Writer> {
        let WriteJob {
            input,
            windows,
            target,
            target_pid,
            step,
            chunks,
            pause_on_user_input,
        } = job;
        let touched = Arc::new(AtomicBool::new(false));
        let watch = if pause_on_user_input {
            let flag = Arc::clone(&touched);
            match input.monitor_user(
                target_pid,
                Box::new(move |_: UserActivity| flag.store(true, Ordering::Relaxed)),
            ) {
                Ok(handle) => Some(handle),
                Err(e) => {
                    // Without the hook the session still works; it just cannot pause itself.
                    tracing::warn!("user-input monitor unavailable: {e}");
                    None
                }
            }
        } else {
            None
        };
        let writer = Rc::new(Writer {
            input,
            windows,
            target,
            step,
            session: RefCell::new(WriteSession::new(chunks, 0)),
            touched,
            watch: RefCell::new(watch),
            timer: RefCell::new(None),
            started: std::time::Instant::now(),
            report,
            idle_beats: Cell::new(0),
            focus_grace_until_ms: Cell::new(0),
        });
        let this = Rc::clone(&writer);
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(BEAT_MS),
            move || this.tick(),
        );
        *writer.timer.borrow_mut() = Some(timer);
        writer
    }

    /// Step this writer belongs to (used to address its card).
    pub fn step(&self) -> StepId {
        self.step
    }

    pub fn state(&self) -> SessionState {
        self.session.borrow().state()
    }

    /// Milliseconds since the session started — the session's clock.
    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// True once the user has moved the focus somewhere other than the document we are writing to.
    ///
    /// The keyboard channel types into whatever has focus, so continuing would mean dragging the
    /// target back to the foreground on every beat — fighting the user for their own keyboard.
    /// Treat it exactly like the user typing: pause and wait.
    fn lost_focus(&self) -> bool {
        // Before the first chunk the target is not in front yet: `type_text` brings it there.
        if self.session.borrow().typed() == 0 || self.now_ms() < self.focus_grace_until_ms.get() {
            return false;
        }
        match self.windows.foreground() {
            Ok(Some(w)) => w.id != self.target,
            // No foreground window for a moment (Windows switching between windows).
            Ok(None) => false,
            // Where the keys would go cannot be checked: stop rather than type blind.
            Err(_) => true,
        }
    }

    fn tick(self: &Rc<Self>) {
        let interrupted = self.touched.swap(false, Ordering::Relaxed) || self.lost_focus();
        // Only ask about the IME when a composition could actually be ours to wait for.
        let composing = !interrupted && self.input.ime_composing();
        let beat = self
            .session
            .borrow_mut()
            .beat(self.now_ms(), interrupted, composing);
        match beat {
            Beat::Idle => {
                self.idle_beats.set(self.idle_beats.get() + 1);
            }
            Beat::Write(text) => {
                let chars = text.chars().count();
                if let Err(e) = self.input.type_text(self.target, &text) {
                    tracing::warn!("type_text failed: {e}");
                    // What was reported as typed must be what is in the document.
                    self.session.borrow_mut().unwrite();
                    self.session.borrow_mut().stop();
                    self.finish(false, Some(e.to_string()));
                    return;
                }
                let (done, total) = {
                    let s = self.session.borrow();
                    (s.typed(), s.total())
                };
                tracing::trace!(chars, done, total, "wrote");
                (self.report)(Progress::Typed { done, total });
                if self.session.borrow().finished() {
                    self.finish(true, None);
                }
            }
            Beat::Paused => {
                tracing::info!("paused: the user is editing the document");
                (self.report)(Progress::Paused);
            }
            Beat::Ended => self.finish(true, None),
        }
    }

    /// Hold the session on request (step card "pause").
    pub fn pause(self: &Rc<Self>) {
        self.session.borrow_mut().pause();
        if self.state() == SessionState::Paused {
            (self.report)(Progress::Paused);
        }
    }

    /// Continue after a pause (step card "continue" / the paused banner).
    ///
    /// The click that resumes happens in *our* window, so the document is not in front any more.
    /// Hand the focus back first, or the very next beat would see the focus gone and pause again.
    pub fn resume(self: &Rc<Self>) {
        if let Err(e) = self.windows.bring_to_front(self.target) {
            tracing::warn!("could not focus the document to resume: {e}");
        }
        self.touched.store(false, Ordering::Relaxed);
        let was_paused = self.state() == SessionState::Paused;
        self.session.borrow_mut().resume(self.now_ms());
        if was_paused && self.state() == SessionState::Running {
            self.focus_grace_until_ms
                .set(self.now_ms().saturating_add(FOCUS_GRACE_MS));
            (self.report)(Progress::Resumed);
        }
    }

    /// Cancel the rest of the plan (step card "stop" / the composer's stop button).
    pub fn stop(self: &Rc<Self>) {
        self.session.borrow_mut().stop();
        self.finish(false, None);
    }

    /// Tear down the timer and the hook exactly once, and report the outcome.
    fn finish(self: &Rc<Self>, ok: bool, error: Option<String>) {
        let had_timer = self.timer.borrow_mut().take().is_some();
        self.watch.borrow_mut().take();
        if !had_timer {
            return; // already reported
        }
        let written = self.session.borrow().typed();
        tracing::info!(
            ok,
            written,
            idle_beats = self.idle_beats.get(),
            "writing finished"
        );
        (self.report)(Progress::Finished { ok, written, error });
    }

    /// Text the session never got to write.
    pub fn remaining(&self) -> String {
        self.session.borrow().remaining()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(spec: &[(&str, u32)]) -> Vec<Chunk> {
        spec.iter()
            .map(|(t, d)| Chunk {
                text: (*t).to_owned(),
                delay_ms: *d,
            })
            .collect()
    }

    #[test]
    fn a_write_that_did_not_land_is_taken_back() {
        let mut s = WriteSession::new(chunks(&[("ab", 10), ("cd", 10)]), 0);
        assert_eq!(s.beat(0, false, false), Beat::Write("ab".into()));
        assert_eq!(s.typed(), 2);
        assert_eq!(s.beat(10, false, false), Beat::Write("cd".into()));
        assert!(s.finished());
        s.unwrite();
        assert_eq!(s.typed(), 2, "only the first beat landed");
        assert!(!s.finished());
        assert_eq!(
            s.beat(10, false, false),
            Beat::Write("cd".into()),
            "retried as it was"
        );
    }

    #[test]
    fn chunks_are_written_when_they_come_due() {
        let mut s = WriteSession::new(chunks(&[("a", 50), ("b", 50)]), 0);
        assert_eq!(
            s.beat(0, false, false),
            Beat::Write("a".into()),
            "the first chunk is due at once"
        );
        assert_eq!(s.beat(16, false, false), Beat::Idle, "b is not due before 50 ms");
        assert_eq!(s.beat(48, false, false), Beat::Idle);
        assert_eq!(s.beat(64, false, false), Beat::Write("b".into()));
        assert_eq!(s.state(), SessionState::Done);
        assert_eq!((s.typed(), s.total()), (2, 2));
        assert_eq!(s.beat(80, false, false), Beat::Ended);
    }

    #[test]
    fn one_beat_carries_every_chunk_that_is_already_due() {
        // 2 ms per chunk: at 60 Hz eight of them fall inside a single frame (§9.3 frame alignment).
        let mut s = WriteSession::new(chunks(&[("a", 2), ("b", 2), ("c", 2), ("d", 2)]), 0);
        assert_eq!(s.beat(16, false, false), Beat::Write("abcd".into()));
        assert_eq!(s.typed(), 4);
    }

    #[test]
    fn user_input_pauses_and_the_rest_is_kept() {
        let mut s = WriteSession::new(chunks(&[("one ", 10), ("two ", 10), ("three", 10)]), 0);
        assert_eq!(s.beat(0, false, false), Beat::Write("one ".into()));
        assert_eq!(
            s.beat(16, true, false),
            Beat::Paused,
            "a keystroke pauses the session"
        );
        assert_eq!(s.state(), SessionState::Paused);
        assert_eq!(
            s.beat(32, false, false),
            Beat::Idle,
            "nothing is written while paused"
        );
        assert_eq!(
            s.remaining(),
            "two three",
            "the unwritten text is available for replanning"
        );
        s.resume(100);
        assert_eq!(
            s.beat(100, false, false),
            Beat::Write("two ".into()),
            "resuming writes immediately"
        );
        s.stop();
        assert_eq!(s.state(), SessionState::Stopped);
        assert_eq!(s.beat(200, false, false), Beat::Ended);
        assert_eq!(s.remaining(), "three");
    }

    #[test]
    fn an_open_ime_composition_holds_the_session() {
        let mut s = WriteSession::new(chunks(&[("字", 10)]), 0);
        assert_eq!(
            s.beat(0, false, true),
            Beat::Idle,
            "never inject into a composition"
        );
        assert_eq!(s.state(), SessionState::Running);
        assert_eq!(
            s.beat(20, false, false),
            Beat::Write("字".into()),
            "written once composing ends"
        );
    }

    #[test]
    fn an_empty_plan_is_done_before_it_starts() {
        let mut s = WriteSession::new(Vec::new(), 0);
        assert_eq!(s.state(), SessionState::Done);
        assert_eq!(s.beat(0, false, false), Beat::Ended);
        assert_eq!(s.total(), 0);
        assert!(s.remaining().is_empty());
    }

    #[test]
    fn stopping_a_paused_session_keeps_the_written_count() {
        let mut s = WriteSession::new(chunks(&[("ab", 10), ("cd", 10)]), 0);
        assert_eq!(s.beat(0, false, false), Beat::Write("ab".into()));
        assert_eq!(s.beat(5, true, false), Beat::Paused);
        s.stop();
        assert_eq!(s.typed(), 2);
        assert!(s.finished());
    }

    #[test]
    fn a_real_plan_finishes_in_about_the_expected_time() {
        let profile = oa_typing::profile_of(&oa_core::settings::TypingSettings::default());
        let text = "Hello from OctoAgent. This line is typed like a human would type it.";
        let plan = oa_typing::plan(text, &profile, 1);
        let mut s = WriteSession::new(plan, 0);
        let mut now = 0;
        let mut written = String::new();
        while !s.finished() && now < 60_000 {
            if let Beat::Write(t) = s.beat(now, false, false) {
                written.push_str(&t);
            }
            now += BEAT_MS;
        }
        assert_eq!(written, text, "every character reaches the document, in order");
        let expected = text.chars().count() as u64 * 1000 / 40;
        assert!(
            now >= expected / 2 && now < expected * 2,
            "{now} ms vs ~{expected} ms at 40 cps"
        );
    }
}
