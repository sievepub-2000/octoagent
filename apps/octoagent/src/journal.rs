//! The task journal (D4): what the running task is, kept on disk while it runs, so that after a
//! crash, a hang or running out of memory the guard can start OctoAgent with `--resume` and the
//! task continues where it stopped - in the same document window when that is still open.
//!
//! `data\task-journal.json` exists only while a task runs; a task that ends (done, failed or
//! stopped by the user) removes it. A task resumed three times without finishing is given up.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Resumes of one task before it is given up.
pub const MAX_ATTEMPTS: u32 = 3;
/// Finished steps kept (the newest).
const MAX_STEPS: usize = 40;
/// Failed steps kept (the newest).
const MAX_FAILED: usize = 20;

/// The running task.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskJournal {
    /// The instruction as the user gave it.
    pub text: String,
    /// The document it works on, as the panel showed it.
    pub doc_label: String,
    /// The document's window (to dock to it again).
    pub window: Option<oa_core::WindowRef>,
    /// What the finished steps did, oldest first.
    pub steps: Vec<String>,
    /// How often it was resumed already.
    pub attempts: u32,
    /// The saved conversation it belongs to: reopened on resume, so the chat, the agent's
    /// context, the goal and the abandoned approaches come back.
    pub session: Option<String>,
    /// What failed steps tried, oldest first.
    pub failed: Vec<String>,
}

impl TaskJournal {
    /// The instruction a resumed task runs with.
    #[must_use]
    pub fn resume_text(&self) -> String {
        let done = if self.steps.is_empty() {
            "(none recorded)".to_owned()
        } else {
            self.steps.join("; ")
        };
        let failed = if self.failed.is_empty() {
            String::new()
        } else {
            format!(
                " Steps that failed before the restart (do not repeat them the same way): {}.",
                self.failed.join("; ")
            )
        };
        format!(
            "{}\n\n[OctoAgent was restarted while doing this task. Steps finished before the restart: {done}.{failed} \
             Read the document first to see what is already there, then continue from where it stopped; \
             do not repeat finished parts.]",
            self.text
        )
    }
}

/// Where the journal lives.
#[must_use]
pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("task-journal.json")
}

#[must_use]
pub fn read(path: &Path) -> Option<TaskJournal> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn write(path: &Path, journal: &TaskJournal) {
    let Ok(text) = serde_json::to_string_pretty(journal) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    let written = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = written {
        tracing::warn!(path = %path.display(), "task journal not written: {e}");
    }
}

/// Add what a finished step did.
pub fn step(path: &Path, summary: &str) {
    let summary = summary.trim();
    if summary.is_empty() {
        return;
    }
    let Some(mut j) = read(path) else { return };
    j.steps.push(summary.chars().take(160).collect());
    if j.steps.len() > MAX_STEPS {
        let cut = j.steps.len() - MAX_STEPS;
        j.steps.drain(..cut);
    }
    write(path, &j);
}

/// Add what a failed step tried.
pub fn failed(path: &Path, summary: &str) {
    let summary = summary.trim();
    if summary.is_empty() {
        return;
    }
    let Some(mut j) = read(path) else { return };
    j.failed.push(summary.chars().take(160).collect());
    if j.failed.len() > MAX_FAILED {
        let cut = j.failed.len() - MAX_FAILED;
        j.failed.drain(..cut);
    }
    write(path, &j);
}

pub fn clear(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), "task journal not removed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_journal_round_trips_keeps_the_newest_steps_and_goes_away() {
        let dir = std::env::temp_dir().join(format!("oa-journal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let p = path(&dir);
        assert_eq!(read(&p), None);
        step(&p, "ignored without a journal");
        assert_eq!(read(&p), None);
        write(
            &p,
            &TaskJournal {
                text: "写一份周报".into(),
                doc_label: "Word · 周报.docx".into(),
                ..TaskJournal::default()
            },
        );
        for i in 0..45 {
            step(&p, &format!("第{i}段"));
        }
        step(&p, "   ");
        let j = read(&p).expect("journal");
        assert_eq!(j.steps.len(), MAX_STEPS);
        assert_eq!(j.steps[0], "第5段");
        let resume = j.resume_text();
        assert!(resume.starts_with("写一份周报\n\n[OctoAgent was restarted"));
        assert!(resume.contains("第44段") && resume.contains("do not repeat finished parts"));
        clear(&p);
        assert_eq!(read(&p), None);
        clear(&p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_journal_keeps_the_session_and_failed_steps() {
        let dir = std::env::temp_dir().join(format!("oa-journal-failed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let p = path(&dir);
        write(
            &p,
            &TaskJournal {
                text: "写书".into(),
                session: Some("abc".into()),
                ..TaskJournal::default()
            },
        );
        for i in 0..25 {
            failed(&p, &format!("失败{i}"));
        }
        let j = read(&p).expect("journal");
        assert_eq!(j.session.as_deref(), Some("abc"));
        assert_eq!(j.failed.len(), MAX_FAILED);
        let text = j.resume_text();
        assert!(
            text.contains("do not repeat them the same way") && text.contains("失败24"),
            "{text}"
        );
        clear(&p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_journal_without_the_new_fields_still_reads() {
        let j: TaskJournal = serde_json::from_str(r#"{"text":"t","steps":["a"],"attempts":1}"#).expect("old");
        assert_eq!((j.session, j.failed.len()), (None, 0));
    }
}
