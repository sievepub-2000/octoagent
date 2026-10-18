//! Holding a running task when the user interrupts it (0.1.25).
//!
//! The window a task works in can go away under it: the user closes it, docks the panel to
//! another window, opens a new document from a tile, or a dialog of the program stays open. The
//! host then holds the task: no tool call runs and so no model turn follows, until the user
//! chooses how to go on. The calls that were waiting are not run at all; each gets the note the
//! host gave on resuming, so the model reads what changed before it acts again.

use std::sync::Arc;

use tokio::sync::watch;

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Running,
    Held { reason: String },
}

/// Shared between the host (which holds and resumes) and the task's tool gate (which waits).
#[derive(Clone)]
pub struct TaskHold {
    state: Arc<watch::Sender<State>>,
    /// What the calls that waited are answered with when the task resumes.
    note: Arc<std::sync::Mutex<String>>,
    /// Counts the holds, so a late resume of an earlier one leaves a newer hold alone.
    holds: Arc<std::sync::atomic::AtomicU64>,
}

impl Default for TaskHold {
    fn default() -> Self {
        Self {
            state: Arc::new(watch::Sender::new(State::Running)),
            note: Arc::new(std::sync::Mutex::new(String::new())),
            holds: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }
}

impl TaskHold {
    /// Hold the task: tool calls wait from now on. `reason` is for the host's own display.
    pub fn hold(&self, reason: impl Into<String>) {
        let reason = reason.into();
        self.holds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.state.send_replace(State::Held { reason });
    }

    /// The current hold, for [`Self::resume_if`].
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.holds.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// [`Self::resume`], unless the task was held again since `generation` was read (a resume
    /// that finishes late, e.g. after attaching a window, must not release a newer hold).
    pub fn resume_if(&self, generation: u64, note: impl Into<String>) -> bool {
        if self.generation() != generation {
            return false;
        }
        self.resume(note);
        true
    }

    /// Let the task go on. The calls that were waiting are not run; they are answered with
    /// `note` (what changed, and what the user chose), so the model plans its next step anew.
    pub fn resume(&self, note: impl Into<String>) {
        *self
            .note
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = note.into();
        self.state.send_replace(State::Running);
    }

    /// Whether the task is held now.
    #[must_use]
    pub fn is_held(&self) -> bool {
        matches!(*self.state.borrow(), State::Held { .. })
    }

    /// Why the task is held, when it is.
    #[must_use]
    pub fn reason(&self) -> Option<String> {
        match &*self.state.borrow() {
            State::Held { reason } => Some(reason.clone()),
            State::Running => None,
        }
    }

    /// Before a tool call: `None` to run it; when the task was held, waits until it is resumed
    /// and returns the note the call is answered with instead of running.
    pub(crate) async fn wait(&self) -> Option<String> {
        let mut rx = self.state.subscribe();
        if !matches!(*rx.borrow_and_update(), State::Held { .. }) {
            return None;
        }
        let _ = rx.wait_for(|s| matches!(s, State::Running)).await;
        let note = self
            .note
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Some(if note.is_empty() {
            "Not run: the user interrupted the task. Check the current state before going on.".to_owned()
        } else {
            note
        })
    }
}

#[cfg(test)]
mod tests {
    use super::TaskHold;

    #[tokio::test]
    async fn a_call_waits_while_held_and_is_answered_with_the_note() {
        let hold = TaskHold::default();
        assert_eq!(hold.wait().await, None, "running: the call runs");
        hold.hold("Word closed");
        assert!(hold.is_held());
        assert_eq!(hold.reason().as_deref(), Some("Word closed"));
        let waiting = tokio::spawn({
            let hold = hold.clone();
            async move { hold.wait().await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiting.is_finished(), "held: no call runs");
        hold.resume("Not run: now docked to Book1 - Excel.");
        assert_eq!(
            waiting.await.ok().flatten().as_deref(),
            Some("Not run: now docked to Book1 - Excel.")
        );
        assert!(!hold.is_held());
        assert_eq!(hold.wait().await, None, "after resuming, new calls run");
    }

    #[test]
    fn a_late_resume_leaves_a_newer_hold_alone() {
        let hold = TaskHold::default();
        hold.hold("Word closed");
        let first = hold.generation();
        hold.hold("Excel closed");
        assert!(!hold.resume_if(first, "late"), "held again since");
        assert!(hold.is_held());
        assert!(hold.resume_if(hold.generation(), "now"));
        assert!(!hold.is_held());
    }
}
