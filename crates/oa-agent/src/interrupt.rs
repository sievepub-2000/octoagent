//! A running task whose window the user took away (0.1.25).
//!
//! The same for every docked program (Word, Excel, PowerPoint, WPS, Publisher, Visio, OneNote,
//! Project, Access, Outlook, PDF readers, text editors, picture editors, browsers, custom apps):
//! the dock engine's states and the program's open dialogs are judged here, against the window
//! the task started on, and an interruption holds the task ([`crate::hold`]) until the user
//! chooses on the chat card how to go on.

use std::time::{Duration, Instant};

use oa_core::WindowRef;
use oa_core::bus::DockState;

/// How long a dock to a new window counts as the agent's own after it asked for one
/// (`document.create`, `file.show`): opening a program can take that long.
pub const EXPECT_FOR: Duration = Duration::from_secs(30);

/// A dialog of the task's program open this long holds the task.
pub const DIALOG_AFTER: Duration = Duration::from_secs(5);

/// A held task nobody answers ends after this.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(10 * 60);

/// What took the window away.
#[derive(Clone, Debug, PartialEq)]
pub enum Interruption {
    /// The task's window was closed (or the dock lost it).
    Closed { from: WindowRef },
    /// The panel is docked to another window now (a tile opened one, the user re-docked).
    Switched { from: WindowRef, to: WindowRef },
    /// The task's window was minimized or hidden.
    Hidden { from: WindowRef },
    /// The program has shown a dialog for [`DIALOG_AFTER`].
    Dialog { from: WindowRef, title: String },
    /// The document the task held is gone (closed, switched, saved under another name).
    SessionLost { from: WindowRef, why: String },
}

impl Interruption {
    /// The task's window.
    pub fn from(&self) -> &WindowRef {
        match self {
            Self::Closed { from }
            | Self::Switched { from, .. }
            | Self::Hidden { from }
            | Self::Dialog { from, .. }
            | Self::SessionLost { from, .. } => from,
        }
    }

    /// The window the task could continue in, when the panel is docked to another one.
    pub fn new_target(&self) -> Option<&WindowRef> {
        match self {
            Self::Switched { to, .. } => Some(to),
            _ => None,
        }
    }

    /// The card's question, in the user's language.
    pub fn question(&self, t: &dyn Fn(&str) -> String) -> String {
        let from = window_name(self.from());
        let what = match self {
            Self::Closed { .. } => t("{0} was closed").replace("{0}", &from),
            Self::Switched { to, .. } => t("{0} was switched to {1}")
                .replace("{0}", &from)
                .replace("{1}", &window_name(to)),
            Self::Hidden { .. } => t("{0} was minimized").replace("{0}", &from),
            Self::Dialog { title, .. } => t("{0} is showing “{1}”")
                .replace("{0}", &from)
                .replace("{1}", title),
            Self::SessionLost { .. } => {
                t("The document in {0} is no longer the one the task worked on").replace("{0}", &from)
            }
        };
        format!("{what}{}", t(", the task is paused. What next?"))
    }

    /// Why, for the log and the model.
    pub fn reason(&self) -> String {
        let from = window_name(self.from());
        match self {
            Self::Closed { .. } => format!("the user closed \"{from}\""),
            Self::Switched { to, .. } => {
                format!("the user switched from \"{from}\" to \"{}\"", window_name(to))
            }
            Self::Hidden { .. } => format!("the user minimized \"{from}\""),
            Self::Dialog { title, .. } => format!("\"{from}\" is showing the dialog \"{title}\""),
            Self::SessionLost { why, .. } => format!("the document in \"{from}\" is gone ({why})"),
        }
    }
}

/// How the user chose to go on.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    /// In the window the panel is docked to now.
    ContinueNew(WindowRef),
    /// In the task's own window, which still exists.
    ContinueOld,
    /// What they typed: read it, then go on.
    Steer(String),
}

/// The note the calls that waited are answered with, so the model knows what changed.
pub fn resume_note(why: &Interruption, choice: &Choice) -> String {
    let then = match choice {
        Choice::ContinueNew(to) => format!(
            "The user chose to continue in \"{}\" ({:?}); the task works there from now on. Read its current state before you change anything.",
            window_name(to),
            to.app
        ),
        Choice::ContinueOld => format!(
            "The user chose to continue in \"{}\". Read its current state again before you change anything: it may have changed meanwhile.",
            window_name(why.from())
        ),
        Choice::Steer(_) => "The user wrote a message instead; read it and do what it says.".to_owned(),
    };
    let gone = match why {
        Interruption::Closed { from } => format!(
            " \"{}\" is closed now: do not say in your answer that it is open.",
            window_name(from)
        ),
        _ => String::new(),
    };
    format!(
        "Not run: the task was paused because {}.{gone} {then}",
        why.reason()
    )
}

/// The windows the user closed while the task ran, from the notes its held calls were answered
/// with (see [`resume_note`]).
pub fn closed_during<'a>(results: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    const MARK: &str = "because the user closed \"";
    let mut out: Vec<String> = Vec::new();
    for r in results {
        if let Some(at) = r.find(MARK)
            && let Some(len) = r[at + MARK.len()..].find('"')
        {
            let name = r[at + MARK.len()..at + MARK.len() + len].to_owned();
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Whether the final `answer` says the window `closed` (its title) is open: it names the file
/// the window showed together with an "open" word, and says nothing about it being closed
/// (0.1.25: after the user closed the held Notepad window the answer still read
/// "已在记事本中打开《晚归.txt》").
pub fn claims_open(answer: &str, closed: &str) -> bool {
    let answer = answer.to_lowercase();
    // "晚归.txt - 记事本" → "晚归.txt" and "晚归"; an unsaved title starts with '*'.
    let file = closed
        .split(" - ")
        .next()
        .unwrap_or(closed)
        .trim()
        .trim_start_matches('*')
        .trim()
        .to_lowercase();
    let stem = file.rsplit_once('.').map_or(file.as_str(), |(s, _)| s).to_owned();
    let names = [file.as_str(), stem.as_str()];
    let named = names.iter().any(|n| n.chars().count() >= 2 && answer.contains(n));
    let open = ["打开", "开着", "open"].iter().any(|w| answer.contains(w));
    let says_closed = ["关闭", "关掉", "关了", "closed"]
        .iter()
        .any(|w| answer.contains(w));
    named && open && !says_closed
}

/// The window's name for people: its title, else its program.
pub fn window_name(w: &WindowRef) -> String {
    let title = w.title.trim();
    if title.is_empty() {
        w.process.clone()
    } else {
        title.to_owned()
    }
}

/// The dock engine's state while a task runs on `task`: an interruption, or `None`. `expected`
/// is the agent's own request for a new window (`DockTo` names it, `file.show` does not), still
/// within [`EXPECT_FOR`]; such a dock is the task following its own document, not the user.
///
/// A task with no window yet (it started with the panel floating) takes the window the agent
/// asked to dock to (the document it just opened), from then on judged like any other. A window
/// the user docks to on their own does not become the task's: the task is not retargeted silently.
pub fn judge_dock(
    state: &DockState,
    task: Option<&WindowRef>,
    expected: Option<&(Option<oa_core::WindowId>, Instant)>,
) -> Judgement {
    let agents = |target: &WindowRef| {
        expected.is_some_and(|(id, at)| at.elapsed() < EXPECT_FOR && id.is_none_or(|id| id == target.id))
    };
    let Some(task) = task else {
        return match state {
            DockState::Docked { target, .. } if agents(target) => Judgement::Follow(target.clone()),
            _ => Judgement::Same,
        };
    };
    match state {
        DockState::Docked { target, .. } if target.id == task.id => Judgement::Same,
        DockState::Docked { target, .. } => {
            if agents(target) {
                Judgement::Follow(target.clone())
            } else {
                Judgement::Interrupt(Interruption::Switched {
                    from: task.clone(),
                    to: target.clone(),
                })
            }
        }
        DockState::TargetHidden { target } if target.id == task.id => {
            Judgement::Interrupt(Interruption::Hidden { from: task.clone() })
        }
        DockState::Lost { .. } => Judgement::Interrupt(Interruption::Closed { from: task.clone() }),
        // Undocking by hand, picking a window, another window hidden: the task's window is
        // still there and nothing else took its place.
        DockState::TargetHidden { .. } | DockState::Floating | DockState::Picking { .. } => Judgement::Same,
    }
}

/// What a dock change means for the running task.
#[derive(Clone, Debug, PartialEq)]
pub enum Judgement {
    /// Nothing for the task.
    Same,
    /// The agent opened this window itself: the task works there now.
    Follow(WindowRef),
    /// The user took the window away.
    Interrupt(Interruption),
}

/// Whether a failed step says the task's document is gone (the program closed it, or the
/// session to it ended), whatever the program.
pub fn session_lost(summary: &str) -> bool {
    let s = summary.to_ascii_lowercase();
    [
        "unknown session",
        "connection to the office application was lost",
        "window lost",
        "window is gone",
        // `ToolError::Fatal` for a closed or unreachable Office document (`args.rs`).
        "document window was closed or is no longer reachable",
    ]
    .iter()
    .any(|m| s.contains(m))
}

/// Dialogs of the task's program, by handle, with when each was first seen; the first that has
/// been open for [`DIALOG_AFTER`] (and was not reported yet) is returned.
#[derive(Default)]
pub struct DialogWatch {
    seen: std::collections::HashMap<isize, (Instant, bool)>,
}

impl DialogWatch {
    /// The dialogs open now (handle, title); the one to report, if any.
    pub fn update(&mut self, open: &[(isize, String)], now: Instant) -> Option<String> {
        self.seen.retain(|h, _| open.iter().any(|(o, _)| o == h));
        let mut due = None;
        for (handle, title) in open {
            let (since, reported) = self.seen.entry(*handle).or_insert((now, false));
            if !*reported && now.duration_since(*since) >= DIALOG_AFTER && due.is_none() {
                *reported = true;
                due = Some(title.clone());
            }
        }
        due
    }

    pub fn clear(&mut self) {
        self.seen.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_core::{AppKind, WindowId};

    fn win(id: u64, app: AppKind, title: &str, process: &str) -> WindowRef {
        WindowRef {
            id: WindowId(id),
            pid: u32::try_from(id).unwrap_or(1),
            app,
            title: title.into(),
            process: process.into(),
            class: String::new(),
        }
    }

    fn docked(w: &WindowRef) -> DockState {
        DockState::Docked {
            target: w.clone(),
            side: oa_core::bus::DockSide::Right,
        }
    }

    /// One window of each program family.
    fn every_family() -> Vec<WindowRef> {
        [
            (AppKind::Word, "报告.docx - Word", "WINWORD.EXE"),
            (AppKind::Excel, "Book1 - Excel", "EXCEL.EXE"),
            (AppKind::PowerPoint, "演示.pptx - PowerPoint", "POWERPNT.EXE"),
            (AppKind::WpsWriter, "文档1 - WPS 文字", "wps.exe"),
            (AppKind::Publisher, "Publication1 - Publisher", "MSPUB.EXE"),
            (AppKind::Visio, "Drawing1 - Visio", "VISIO.EXE"),
            (AppKind::OneNote, "笔记 - OneNote", "ONENOTE.EXE"),
            (AppKind::Project, "Project1 - Project", "WINPROJ.EXE"),
            (AppKind::Access, "db - Access", "MSACCESS.EXE"),
            (AppKind::Outlook, "收件箱 - Outlook", "OUTLOOK.EXE"),
            (AppKind::PdfViewer, "a.pdf - Reader", "AcroRd32.exe"),
            (AppKind::TextEditor, "notes.txt - 记事本", "notepad.exe"),
            (AppKind::ImageEditor, "pic.png - 画图", "mspaint.exe"),
            (AppKind::Browser, "OctoAgent - Edge", "msedge.exe"),
            (AppKind::Other, "Custom", "custom.exe"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (app, title, process))| win(100 + i as u64, app, title, process))
        .collect()
    }

    #[test]
    fn every_program_family_is_judged_the_same_way() {
        let new = win(9, AppKind::Excel, "Book2 - Excel", "EXCEL.EXE");
        for task in every_family() {
            assert_eq!(
                judge_dock(&docked(&task), Some(&task), None),
                Judgement::Same,
                "{task:?}"
            );
            // Closed.
            let lost = DockState::Lost {
                reason: "target_closed".into(),
            };
            assert_eq!(
                judge_dock(&lost, Some(&task), None),
                Judgement::Interrupt(Interruption::Closed { from: task.clone() })
            );
            // A tile opened another window, or the user docked elsewhere.
            assert_eq!(
                judge_dock(&docked(&new), Some(&task), None),
                Judgement::Interrupt(Interruption::Switched {
                    from: task.clone(),
                    to: new.clone()
                })
            );
            // Minimized.
            let hidden = DockState::TargetHidden { target: task.clone() };
            assert_eq!(
                judge_dock(&hidden, Some(&task), None),
                Judgement::Interrupt(Interruption::Hidden { from: task.clone() })
            );
            // Undocked by hand: the window is still there.
            assert_eq!(
                judge_dock(&DockState::Floating, Some(&task), None),
                Judgement::Same
            );
        }
    }

    #[test]
    fn a_window_the_agent_opened_itself_is_followed_not_an_interruption() {
        let task = win(1, AppKind::Word, "a.docx - Word", "WINWORD.EXE");
        let made = win(2, AppKind::Word, "b.docx - Word", "WINWORD.EXE");
        let other = win(3, AppKind::TextEditor, "x.txt - 记事本", "notepad.exe");
        let named = (Some(made.id), Instant::now());
        assert_eq!(
            judge_dock(&docked(&made), Some(&task), Some(&named)),
            Judgement::Follow(made.clone())
        );
        // Asked for one window, the user docked to another.
        assert!(matches!(
            judge_dock(&docked(&other), Some(&task), Some(&named)),
            Judgement::Interrupt(Interruption::Switched { .. })
        ));
        // `file.show`: whatever opens next.
        let any = (None, Instant::now());
        assert_eq!(
            judge_dock(&docked(&other), Some(&task), Some(&any)),
            Judgement::Follow(other.clone())
        );
        // Too long ago.
        let stale = (None, Instant::now() - EXPECT_FOR - Duration::from_secs(1));
        assert!(matches!(
            judge_dock(&docked(&other), Some(&task), Some(&stale)),
            Judgement::Interrupt(_)
        ));
    }

    #[test]
    fn a_dialog_open_for_five_seconds_is_reported_once() {
        let mut watch = DialogWatch::default();
        let t0 = Instant::now();
        let open = vec![(7_isize, "另存为".to_owned())];
        assert_eq!(watch.update(&open, t0), None);
        assert_eq!(watch.update(&open, t0 + Duration::from_secs(4)), None);
        assert_eq!(
            watch.update(&open, t0 + Duration::from_secs(5)).as_deref(),
            Some("另存为")
        );
        assert_eq!(watch.update(&open, t0 + Duration::from_secs(9)), None, "once");
        // Closed and opened again: a new dialog.
        assert_eq!(watch.update(&[], t0 + Duration::from_secs(10)), None);
        assert_eq!(watch.update(&open, t0 + Duration::from_secs(11)), None);
        assert_eq!(
            watch.update(&open, t0 + Duration::from_secs(16)).as_deref(),
            Some("另存为")
        );
    }

    #[test]
    fn the_note_says_what_changed_and_what_the_user_chose() {
        let word = win(1, AppKind::Word, "报告.docx - Word", "WINWORD.EXE");
        let excel = win(2, AppKind::Excel, "Book1 - Excel", "EXCEL.EXE");
        let notepad = win(3, AppKind::TextEditor, "notes.txt - 记事本", "notepad.exe");
        let switched = Interruption::Switched {
            from: word.clone(),
            to: excel.clone(),
        };
        let note = resume_note(&switched, &Choice::ContinueNew(excel.clone()));
        assert!(
            note.starts_with("Not run:") && note.contains("Book1 - Excel") && note.contains("报告.docx"),
            "{note}"
        );
        let closed = Interruption::Closed {
            from: notepad.clone(),
        };
        let note = resume_note(&closed, &Choice::Steer("换个标题".into()));
        assert!(note.contains("wrote a message"), "{note}");
        assert!(
            note.contains("do not say in your answer that it is open"),
            "{note}"
        );
        assert_eq!(
            closed_during([note.as_str(), "wrote 12 characters"]),
            ["notes.txt - 记事本"]
        );
        let hidden = Interruption::Hidden { from: word };
        assert!(resume_note(&hidden, &Choice::ContinueOld).contains("Read its current state again"));
        let t = |s: &str| s.to_owned();
        assert_eq!(
            closed.question(&t),
            "notes.txt - 记事本 was closed, the task is paused. What next?"
        );
        assert_eq!(switched.new_target(), Some(&excel));
    }

    #[test]
    fn an_answer_that_calls_a_closed_window_open_is_caught() {
        let closed = "晚归.txt - 记事本";
        assert!(claims_open(
            "已在记事本中打开《晚归.txt》，并写好了 100 字的短文。",
            closed
        ));
        assert!(claims_open(
            "The story is in 晚归.txt, which is open in Notepad.",
            closed
        ));
        assert!(!claims_open(
            "短文已写好，不过《晚归.txt》的窗口已被你关闭，内容没有保存。",
            closed
        ));
        assert!(!claims_open("已打开《春天.txt》并写好。", closed), "another file");
        assert!(!claims_open("短文写好了。", closed));
        assert!(claims_open("已打开 报告 并写好。", "*报告.docx - Word"));
    }

    #[test]
    fn lost_documents_are_recognised_in_step_summaries() {
        assert!(session_lost("ERROR: unknown session"));
        assert!(session_lost("connection to the office application was lost"));
        assert!(!session_lost("wrote 120 characters"));
        // The exact text `document.*` tools fail with when the window was closed.
        let fatal = crate::args::office_error(oa_office::OfficeError::Disconnected);
        assert!(session_lost(&fatal.to_string()), "{fatal}");
        assert!(session_lost(
            "The document window was closed or is no longer reachable."
        ));
    }

    #[test]
    fn a_task_that_started_floating_follows_its_own_document_and_is_held_when_it_closes() {
        for made in every_family() {
            // `document.create` (or `file.show`) docked the panel to the window it opened.
            let asked = (Some(made.id), Instant::now());
            assert_eq!(
                judge_dock(&docked(&made), None, Some(&asked)),
                Judgement::Follow(made.clone()),
                "{made:?}"
            );
            // The user docking to a window on their own does not make it the task's.
            assert_eq!(judge_dock(&docked(&made), None, None), Judgement::Same);
            // Nothing else is anything to a task with no window yet.
            let lost = DockState::Lost {
                reason: "target_closed".into(),
            };
            assert_eq!(judge_dock(&lost, None, None), Judgement::Same);
            assert_eq!(judge_dock(&DockState::Floating, None, None), Judgement::Same);
            // From then on it is the task's window: the user closing it holds the task.
            assert_eq!(
                judge_dock(&lost, Some(&made), None),
                Judgement::Interrupt(Interruption::Closed { from: made.clone() })
            );
        }
    }
}
