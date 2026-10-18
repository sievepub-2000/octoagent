//! Conversation bridge (§6.6): keeps one panel's `ChatVM.items` model in sync with bus events.
//!
//! The model is append-mostly; rows are addressed by id (user/agent/step/approval/plan/system).
//! Agent text streams into the current agent bubble; a tool step closes the bubble so later text
//! starts a new bubble below the step card, matching the order in which things happened.
//!
//! While the model works without showing anything (it can think for minutes before a long text,
//! D6) a "Planning…" row counts the seconds, and reasoning the model streams is kept in it,
//! collapsed. The row appears after [`QUIET_DELAY`] without output, or as soon as reasoning
//! arrives, and closes as "Planned · N s" at the first text or tool call.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use oa_core::bus::{Event, StepStatus};
use oa_core::{StepId, TaskId};
use oa_ui::i18n::Translator;
use oa_ui::{ChatItem, GoalView, MdBlock};
use slint::{Model, ModelRc, SharedString, VecModel};

/// Markdown → blocks function (provided by `oa_ui::markdown`).
pub type MdFn = fn(&str) -> Vec<MdBlock>;

/// Quiet time after which the planning / thinking row appears.
pub const QUIET_DELAY: Duration = Duration::from_secs(2);
/// Reasoning kept in a row, in bytes (the latest part).
const MAX_REASONING: usize = 16_000;

/// The model is working and has not shown anything since `since`.
struct Thinking {
    task: TaskId,
    since: Instant,
    /// Before the task's first text or tool call ("Planning"), else between steps ("Thinking").
    planning: bool,
    /// Id of the row once it is shown.
    item: Option<String>,
    reasoning: String,
    shown_secs: u64,
}

struct Streaming {
    task: TaskId,
    item: String,
    markdown: String,
    dirty: bool,
    /// The bubble's blocks, changed row by row as text arrives (see [`sync_blocks`]).
    blocks: Rc<VecModel<MdBlock>>,
}

/// Two blocks show the same (`==` compares a table's cell model by identity, not content).
fn same_block(a: &MdBlock, b: &MdBlock) -> bool {
    a.kind == b.kind
        && a.text == b.text
        && a.lang == b.lang
        && a.cols == b.cols
        && a.styled == b.styled
        && a.cells.row_count() == b.cells.row_count()
        && a.cells.iter().zip(b.cells.iter()).all(|(x, y)| x == y)
}

/// Make `model` hold `new`, touching only the rows that differ: while an answer streams only
/// its last block changes, so the blocks above are not laid out again on every frame.
fn sync_blocks(model: &VecModel<MdBlock>, new: Vec<MdBlock>) {
    let len = new.len();
    for (i, b) in new.into_iter().enumerate() {
        if i >= model.row_count() {
            model.push(b);
        } else if !model.row_data(i).is_some_and(|old| same_block(&old, &b)) {
            model.set_row_data(i, b);
        }
    }
    while model.row_count() > len {
        model.remove(model.row_count() - 1);
    }
}

/// One panel's conversation list.
pub struct ChatModel {
    items: Rc<VecModel<ChatItem>>,
    rows: HashMap<String, usize>,
    streaming: Option<Streaming>,
    bubble_seq: u32,
    md: MdFn,
    model_name: String,
    thinking: Option<Thinking>,
    thinking_seq: u32,
    /// The task that is running (set when it starts, cleared when it ends).
    running: Option<TaskId>,
}

fn strings(v: &[String]) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        v.iter().map(SharedString::from).collect::<Vec<_>>(),
    )))
}

fn blocks(v: Vec<MdBlock>) -> ModelRc<MdBlock> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}

/// Local wall-clock label "HH:MM".
fn time_label() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    format!("{:02}:{:02}", now.hour(), now.minute())
}

/// App tile id for a tool name ("word.write_text" → "word").
pub fn app_of_tool(tool: &str) -> &'static str {
    match tool.split('.').next().unwrap_or("") {
        "word" => "word",
        "excel" => "excel",
        "ppt" => "ppt",
        "pdf" => "pdf",
        "ocr" => "ocr",
        "kb" => "kb",
        _ => "",
    }
}

impl ChatModel {
    pub fn new(md: MdFn) -> ChatModel {
        ChatModel {
            items: Rc::new(VecModel::default()),
            rows: HashMap::new(),
            streaming: None,
            bubble_seq: 0,
            md,
            model_name: String::new(),
            thinking: None,
            thinking_seq: 0,
            running: None,
        }
    }

    /// Model to assign to `ChatVM.items`.
    pub fn model(&self) -> ModelRc<ChatItem> {
        ModelRc::from(self.items.clone())
    }

    /// Model short name shown on agent bubbles.
    pub fn set_model_name(&mut self, name: &str) {
        name.clone_into(&mut self.model_name);
    }

    pub fn len(&self) -> usize {
        self.items.row_count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&mut self) {
        self.items.set_vec(Vec::new());
        self.rows.clear();
        self.streaming = None;
        self.thinking = None;
        self.running = None;
    }

    /// A task was sent to the model: count its planning time from now.
    pub fn task_started(&mut self, task: TaskId) {
        self.task_started_at(task, Instant::now());
    }

    fn task_started_at(&mut self, task: TaskId, now: Instant) {
        self.running = Some(task);
        self.thinking = Some(Thinking {
            task,
            since: now,
            planning: true,
            item: None,
            reasoning: String::new(),
            shown_secs: 0,
        });
    }

    /// Call once per frame: shows the planning row once the model has been quiet for a while and
    /// keeps its seconds current.
    pub fn tick(&mut self, t: &dyn Translator) {
        self.tick_at(Instant::now(), t);
    }

    fn tick_at(&mut self, now: Instant, t: &dyn Translator) {
        let Some(th) = self.thinking.as_ref() else { return };
        let elapsed = now.saturating_duration_since(th.since);
        if th.item.is_none() {
            if elapsed >= QUIET_DELAY {
                self.show_thinking(now, t);
            }
            return;
        }
        let secs = elapsed.as_secs();
        if secs != th.shown_secs {
            let id = th.item.clone().unwrap_or_default();
            if let Some(th) = self.thinking.as_mut() {
                th.shown_secs = secs;
            }
            self.update(&id, |it| it.subtitle = format!("{secs} s").into());
        }
    }

    fn show_thinking(&mut self, now: Instant, t: &dyn Translator) {
        let Some(th) = self.thinking.as_ref() else { return };
        if th.item.is_some() {
            return;
        }
        self.thinking_seq += 1;
        let id = format!("thinking-{}-{}", th.task, self.thinking_seq);
        let secs = now.saturating_duration_since(th.since).as_secs();
        let title = t.tr(if th.planning { "Planning…" } else { "Thinking…" });
        let reasoning = th.reasoning.clone();
        self.push(ChatItem {
            id: id.clone().into(),
            kind: "thinking".into(),
            title: title.into(),
            subtitle: format!("{secs} s").into(),
            status: "running".into(),
            streaming: true,
            text: reasoning.into(),
            time: time_label().into(),
            ..Default::default()
        });
        if let Some(th) = self.thinking.as_mut() {
            th.item = Some(id);
            th.shown_secs = secs;
        }
    }

    fn add_reasoning(&mut self, task: TaskId, text: &str, t: &dyn Translator) {
        if self.thinking.as_ref().is_none_or(|th| th.task != task) {
            // Another task's row is closed, not left spinning.
            self.end_thinking(t);
            self.thinking = Some(Thinking {
                task,
                since: Instant::now(),
                planning: false,
                item: None,
                reasoning: String::new(),
                shown_secs: 0,
            });
        }
        let Some(th) = self.thinking.as_mut() else { return };
        th.reasoning.push_str(text);
        if th.reasoning.len() > MAX_REASONING {
            let mut cut = th.reasoning.len() - MAX_REASONING;
            while !th.reasoning.is_char_boundary(cut) {
                cut += 1;
            }
            th.reasoning.drain(..cut);
        }
        let reasoning = th.reasoning.clone();
        self.show_thinking(Instant::now(), t);
        if let Some(id) = self.thinking.as_ref().and_then(|th| th.item.clone()) {
            self.update(&id, |it| it.text = reasoning.into());
        }
    }

    /// Output arrived (or the task ended): close the row, if one is shown, as "Planned · N s".
    fn end_thinking(&mut self, t: &dyn Translator) {
        let Some(th) = self.thinking.take() else { return };
        let Some(id) = th.item else { return };
        let secs = th.since.elapsed().as_secs();
        let title = t.tr(if th.planning { "Planned" } else { "Thought" });
        self.update(&id, |it| {
            it.title = title.into();
            it.subtitle = format!("{secs} s").into();
            it.status = "done".into();
            it.streaming = false;
        });
    }

    /// Between steps the model works again: count quiet time from now ("Thinking…").
    fn quiet_again(&mut self, t: &dyn Translator) {
        // A row still shown from before this step is closed, not left spinning.
        self.end_thinking(t);
        let Some(task) = self.running else { return };
        self.thinking = Some(Thinking {
            task,
            since: Instant::now(),
            planning: false,
            item: None,
            reasoning: String::new(),
            shown_secs: 0,
        });
    }

    pub fn item(&self, id: &str) -> Option<ChatItem> {
        self.rows.get(id).and_then(|&r| self.items.row_data(r))
    }

    fn push(&mut self, item: ChatItem) {
        let id = item.id.to_string();
        self.items.push(item);
        self.rows.insert(id, self.items.row_count() - 1);
    }

    fn update(&mut self, id: &str, f: impl FnOnce(&mut ChatItem)) {
        if let Some(&row) = self.rows.get(id) {
            if let Some(mut it) = self.items.row_data(row) {
                f(&mut it);
                self.items.set_row_data(row, it);
            }
        }
    }

    /// Append the user's message; returns its id.
    pub fn push_user(&mut self, id: &str, text: &str, attachments: &[String]) {
        self.close_bubble();
        self.push(ChatItem {
            id: id.into(),
            kind: "user".into(),
            text: text.into(),
            attachments: strings(attachments),
            time: time_label().into(),
            ..Default::default()
        });
    }

    /// Append a system line (errors carry a code and a hint).
    pub fn push_system(&mut self, text: &str, error_code: &str, hint: &str) {
        self.close_bubble();
        self.bubble_seq += 1;
        self.push(ChatItem {
            id: format!("sys-{}", self.bubble_seq).into(),
            kind: "system".into(),
            text: text.into(),
            error_code: error_code.into(),
            error_hint: hint.into(),
            time: time_label().into(),
            ..Default::default()
        });
    }

    /// Older messages were summarized: a closed row the user can open to read what was kept
    /// (including "Tried and abandoned").
    pub fn push_compacted(&mut self, summary: &str, t: &dyn Translator) {
        self.close_bubble();
        self.bubble_seq += 1;
        self.push(ChatItem {
            id: format!("compacted-{}", self.bubble_seq).into(),
            kind: "thinking".into(),
            title: t.tr("Earlier messages summarized").into(),
            status: "done".into(),
            text: summary.into(),
            time: time_label().into(),
            ..Default::default()
        });
    }

    /// A saved user message, shown again with its own time.
    pub fn restore_user(&mut self, text: &str, time: &str) {
        self.close_bubble();
        self.bubble_seq += 1;
        self.push(ChatItem {
            id: format!("user-r{}", self.bubble_seq).into(),
            kind: "user".into(),
            text: text.into(),
            time: time.into(),
            ..Default::default()
        });
    }

    /// A saved agent reply.
    pub fn restore_agent(&mut self, text: &str, time: &str) {
        self.close_bubble();
        self.bubble_seq += 1;
        self.push(ChatItem {
            id: format!("agent-r{}", self.bubble_seq).into(),
            kind: "agent".into(),
            text: text.into(),
            blocks: blocks((self.md)(text)),
            model: self.model_name.clone().into(),
            time: time.into(),
            ..Default::default()
        });
    }

    /// A saved step card: a record only (its undo belonged to the session that made it).
    pub fn restore_step(&mut self, title: &str, tool: &str, status: &str, summary: &str, time: &str) {
        self.close_bubble();
        self.bubble_seq += 1;
        self.push(ChatItem {
            id: format!("step-r{}", self.bubble_seq).into(),
            kind: "step".into(),
            title: title.into(),
            app: app_of_tool(tool).into(),
            status: status.into(),
            progress: if status == "done" { 1.0 } else { -1.0 },
            subtitle: summary.into(),
            detail: tool.into(),
            time: time.into(),
            ..Default::default()
        });
    }

    /// The task a restart interrupted, waiting for the user to say whether to continue it
    /// (buttons "resume-yes" / "resume-no"; see `Controller::resume_task`).
    pub fn push_resume(&mut self, id: &str, title: &str, what: &str) {
        self.close_bubble();
        self.push(ChatItem {
            id: id.into(),
            kind: "resume".into(),
            title: title.into(),
            subtitle: what.into(),
            status: "pending".into(),
            time: time_label().into(),
            ..Default::default()
        });
    }

    /// A running task held because its window was taken away: `ways` lists the buttons besides
    /// "stop" ("new": continue in the window docked now, "old": back in the task's own window).
    pub fn push_held(&mut self, id: &str, question: &str, ways: &str) {
        self.close_bubble();
        self.push(ChatItem {
            id: id.into(),
            kind: "held".into(),
            title: question.into(),
            detail: ways.into(),
            status: "pending".into(),
            time: time_label().into(),
            ..Default::default()
        });
    }

    /// A saved note.
    pub fn restore_system(&mut self, text: &str, time: &str) {
        self.close_bubble();
        self.bubble_seq += 1;
        self.push(ChatItem {
            id: format!("sys-r{}", self.bubble_seq).into(),
            kind: "system".into(),
            text: text.into(),
            time: time.into(),
            ..Default::default()
        });
    }

    /// Change a step / approval / plan status (e.g. after the user clicks a button).
    pub fn set_status(&mut self, id: &str, status: &str) {
        self.update(id, |it| it.status = status.into());
    }

    /// Finish the streaming bubble (no caret, final render).
    fn close_bubble(&mut self) {
        if let Some(s) = self.streaming.take() {
            sync_blocks(&s.blocks, (self.md)(&s.markdown));
            let text = s.markdown;
            self.update(&s.item, |it| {
                it.text = text.into();
                it.streaming = false;
            });
        }
    }

    /// Re-render the streaming bubble if new text arrived. Call once per frame (≤ 60 Hz) —
    /// Markdown parsing per delta would be wasteful for fast token streams.
    pub fn flush(&mut self) {
        let Some(s) = self.streaming.as_mut() else { return };
        if !s.dirty {
            return;
        }
        s.dirty = false;
        // The bubble keeps its blocks model: only the rows that changed (the last block, as
        // text streams) are laid out again, not the whole answer on every frame.
        sync_blocks(&s.blocks, (self.md)(&s.markdown));
        let (item, text) = (s.item.clone(), s.markdown.clone());
        self.update(&item, |it| it.text = text.into());
    }

    /// The answer broke off and is written again: empty its bubble and its reasoning, so the new
    /// one is not shown after the old half.
    fn restart_answer(&mut self, task: TaskId) {
        if let Some(s) = self.streaming.as_mut().filter(|s| s.task == task) {
            s.markdown.clear();
            s.dirty = true;
        }
        if let Some(th) = self.thinking.as_mut().filter(|th| th.task == task) {
            th.reasoning.clear();
            if let Some(id) = th.item.clone() {
                self.update(&id, |it| it.text = "".into());
            }
        }
    }

    fn append_text(&mut self, task: TaskId, delta: &str) {
        let same = self.streaming.as_ref().is_some_and(|s| s.task == task);
        if !same {
            self.close_bubble();
            self.bubble_seq += 1;
            let id = format!("agent-{task}-{}", self.bubble_seq);
            self.push(ChatItem {
                id: id.clone().into(),
                kind: "agent".into(),
                streaming: true,
                model: self.model_name.clone().into(),
                time: time_label().into(),
                ..Default::default()
            });
            let model = Rc::new(VecModel::<MdBlock>::default());
            self.update(&id, |it| it.blocks = ModelRc::from(Rc::clone(&model)));
            self.streaming = Some(Streaming {
                task,
                item: id,
                markdown: String::new(),
                dirty: false,
                blocks: model,
            });
        }
        if let Some(s) = self.streaming.as_mut() {
            s.markdown.push_str(delta);
            s.dirty = true;
        }
    }

    /// Apply one bus event. Returns true when the list changed in a way that should scroll.
    pub fn apply(&mut self, ev: &Event, t: &dyn Translator) -> bool {
        match ev {
            Event::AssistantDelta { task, text } => {
                self.end_thinking(t);
                self.append_text(*task, text);
                true
            }
            Event::ReasoningDelta { task, text } => {
                self.add_reasoning(*task, text, t);
                true
            }
            Event::AnswerRestarted { task } => {
                self.restart_answer(*task);
                true
            }
            Event::ToolStarted {
                step, tool, title, ..
            } => {
                self.end_thinking(t);
                self.close_bubble();
                self.push(ChatItem {
                    id: step_id(*step).into(),
                    kind: "step".into(),
                    title: title.as_str().into(),
                    app: app_of_tool(tool).into(),
                    status: "running".into(),
                    progress: -1.0,
                    detail: tool.as_str().into(),
                    time: time_label().into(),
                    ..Default::default()
                });
                true
            }
            Event::ToolProgress {
                step,
                done,
                total,
                note,
            } => {
                #[allow(clippy::cast_precision_loss)] // progress ratio for display only
                let p = if *total > 0 {
                    *done as f32 / *total as f32
                } else {
                    -1.0
                };
                let typed = i32::try_from(*done).unwrap_or(i32::MAX);
                let note = note.clone();
                self.update(&step_id(*step), |it| {
                    it.progress = p;
                    it.typed = typed;
                    if !note.is_empty() {
                        it.subtitle = note.into();
                    }
                });
                false
            }
            Event::StepFinished {
                step,
                status,
                summary,
                undoable,
            } => {
                self.quiet_again(t);
                let st = step_status(*status);
                let (summary, undoable) = (summary.clone(), *undoable);
                self.update(&step_id(*step), |it| {
                    it.status = st.into();
                    it.progress = if st == "done" { 1.0 } else { it.progress };
                    if !summary.is_empty() {
                        it.subtitle = summary.into();
                    }
                    it.can_undo = undoable && st == "done";
                });
                false
            }
            Event::ApprovalRequested {
                request_id,
                title,
                detail,
                risk,
                ..
            } => {
                self.end_thinking(t);
                self.close_bubble();
                self.push(ChatItem {
                    id: format!("approval-{request_id}").into(),
                    kind: "approval".into(),
                    title: title.as_str().into(),
                    subtitle: format!("{detail}\n{}", risk_label(t, risk)).trim().into(),
                    status: "pending".into(),
                    time: time_label().into(),
                    ..Default::default()
                });
                true
            }
            Event::PlanProposed { task, steps } => {
                self.end_thinking(t);
                self.close_bubble();
                self.push(ChatItem {
                    id: format!("plan-{task}").into(),
                    kind: "plan".into(),
                    title: t.tr("Plan").into(),
                    plan_steps: strings(steps),
                    status: "proposed".into(),
                    time: time_label().into(),
                    ..Default::default()
                });
                true
            }
            Event::TaskFinished { task, .. } => {
                // Only this task's state: a late event of an older task must not end a newer one.
                if self.running.is_none_or(|r| r == *task) {
                    self.running = None;
                }
                if self.thinking.as_ref().is_some_and(|th| th.task == *task) {
                    self.end_thinking(t);
                }
                self.close_bubble();
                false
            }
            Event::Notice { text } => {
                self.push_system(text, "", "");
                true
            }
            Event::Error { error } => {
                // A request that fails while the model is still planning: stop the "Planning…" row.
                self.end_thinking(t);
                let code = error.code.to_string();
                let text = localized_or(t.trc("error", &code), &code, &error.message);
                let hint = localized_or(t.trc("error-hint", &code), &code, "");
                self.push_system(&text, &code, &hint);
                true
            }
            _ => false,
        }
    }
}

/// Use the translation when one exists (the translator returns the msgid itself when missing).
/// What an approval's risk means, for the card (`risk` is `agent_host::risk_name`).
fn risk_label(t: &dyn Translator, risk: &str) -> String {
    match risk {
        "read" => t.tr("Only reads"),
        "edit_doc" => t.tr("Changes the document"),
        "save_file" => t.tr("Saves a file"),
        "file_system" => t.tr("Works with files on this computer"),
        "network" => t.tr("Goes on the internet"),
        "external" => t.tr("Acts in another program or service"),
        "destructive" => t.tr("High risk: confirmed every time"),
        other => other.to_owned(),
    }
}

fn localized_or(translated: String, msgid: &str, fallback: &str) -> String {
    if translated == msgid {
        fallback.to_owned()
    } else {
        translated
    }
}

/// Row id of a step card.
/// The goal bar's view of the conversation's pinned state (no goal: an empty text hides the bar).
pub fn goal_view(state: &oa_agent::pinned::PinnedState) -> GoalView {
    let Some(goal) = &state.goal else {
        return GoalView::default();
    };
    let abandoned: Vec<String> = state
        .abandoned
        .entries()
        .iter()
        .rev()
        .map(|a| format!("{} → {}", a.approach, a.reason))
        .collect();
    GoalView {
        text: goal.objective.clone().into(),
        criteria: strings(&goal.done_when),
        status: goal.status.as_str().into(),
        source: match goal.source {
            oa_agent::pinned::GoalSource::User => "user",
            oa_agent::pinned::GoalSource::Agent => "agent",
        }
        .into(),
        progress: goal.progress.clone().into(),
        abandoned: strings(&abandoned),
    }
}

pub fn step_id(step: StepId) -> String {
    format!("step-{step}")
}

fn step_status(s: StepStatus) -> &'static str {
    match s {
        StepStatus::Running => "running",
        StepStatus::Paused => "paused",
        StepStatus::Done => "done",
        StepStatus::Failed => "failed",
        StepStatus::Undone => "undone",
    }
}

/// What a copy button puts on the clipboard: an answer's Markdown source, a message's text, a
/// step's or request's title with its details. `None` when there is nothing to copy.
#[must_use]
pub fn copy_text(item: &ChatItem) -> Option<String> {
    let text = match item.kind.as_str() {
        "step" | "approval" | "plan" => {
            let mut out = item.title.to_string();
            for extra in [item.subtitle.as_str(), item.detail.as_str()] {
                if !extra.trim().is_empty() {
                    out.push('\n');
                    out.push_str(extra);
                }
            }
            out
        }
        _ => item.text.to_string(),
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_blocks_change_in_place() {
        let model = VecModel::<MdBlock>::default();
        sync_blocks(&model, oa_ui::markdown::to_blocks("# Title\n\nfirst"));
        assert_eq!(model.row_count(), 2);
        let title = model.row_data(0);
        sync_blocks(
            &model,
            oa_ui::markdown::to_blocks("# Title\n\nfirst para\n\nsecond"),
        );
        assert_eq!(model.row_count(), 3);
        assert!(
            model
                .row_data(0)
                .zip(title)
                .is_some_and(|(a, b)| a.cells == b.cells),
            "an unchanged block keeps its row (its cell model is the same one)"
        );
        sync_blocks(&model, oa_ui::markdown::to_blocks("# Title"));
        assert_eq!(model.row_count(), 1, "blocks gone from the text are removed");
    }

    struct Id;
    impl Translator for Id {
        fn tr(&self, m: &str) -> String {
            m.to_owned()
        }
        fn trc(&self, _: &str, m: &str) -> String {
            m.to_owned()
        }
        fn trn(&self, s: &str, p: &str, n: u64) -> String {
            if n == 1 { s.to_owned() } else { p.to_owned() }
        }
        fn locale(&self) -> String {
            "en-US".into()
        }
        fn revision(&self) -> u32 {
            0
        }
    }

    fn md(s: &str) -> Vec<MdBlock> {
        vec![MdBlock {
            kind: "para".into(),
            text: s.into(),
            ..Default::default()
        }]
    }

    fn kinds(c: &ChatModel) -> Vec<String> {
        (0..c.len())
            .filter_map(|r| c.items.row_data(r))
            .map(|it| it.kind.to_string())
            .collect()
    }

    fn thinking_row(c: &ChatModel) -> Option<ChatItem> {
        (0..c.len())
            .filter_map(|r| c.items.row_data(r))
            .find(|it| it.kind.as_str() == "thinking")
    }

    #[test]
    fn a_quiet_model_gets_a_planning_row_that_closes_at_the_first_output() {
        let mut c = ChatModel::new(md);
        let task = TaskId::new();
        let start = Instant::now();
        c.task_started_at(task, start);
        c.tick_at(start + Duration::from_millis(1500), &Id);
        assert!(thinking_row(&c).is_none(), "not before the quiet delay");
        c.tick_at(start + Duration::from_secs(3), &Id);
        let row = thinking_row(&c).expect("shown after 2 s");
        assert_eq!(
            (row.title.as_str(), row.subtitle.as_str(), row.status.as_str()),
            ("Planning…", "3 s", "running")
        );
        c.tick_at(start + Duration::from_secs(95), &Id);
        assert_eq!(
            thinking_row(&c).map(|r| r.subtitle.to_string()).as_deref(),
            Some("95 s")
        );
        c.apply(
            &Event::ReasoningDelta {
                task,
                text: "先列提纲，".into(),
            },
            &Id,
        );
        c.apply(
            &Event::ReasoningDelta {
                task,
                text: "再写各节。".into(),
            },
            &Id,
        );
        assert_eq!(
            thinking_row(&c).map(|r| r.text.to_string()).as_deref(),
            Some("先列提纲，再写各节。")
        );
        c.apply(
            &Event::AssistantDelta {
                task,
                text: "# 报告".into(),
            },
            &Id,
        );
        let row = thinking_row(&c).unwrap();
        assert_eq!(
            (row.title.as_str(), row.status.as_str(), row.streaming),
            ("Planned", "done", false)
        );
        assert_eq!(kinds(&c), ["thinking", "agent"], "the row stays above the answer");
    }

    #[test]
    fn a_quick_answer_shows_no_planning_row_but_reasoning_shows_at_once() {
        let mut c = ChatModel::new(md);
        let task = TaskId::new();
        let start = Instant::now();
        c.task_started_at(task, start);
        c.tick_at(start + Duration::from_millis(800), &Id);
        c.apply(
            &Event::AssistantDelta {
                task,
                text: "好的".into(),
            },
            &Id,
        );
        c.tick_at(start + Duration::from_secs(5), &Id);
        assert_eq!(kinds(&c), ["agent"]);

        let mut c = ChatModel::new(md);
        c.task_started_at(task, Instant::now());
        c.apply(
            &Event::ReasoningDelta {
                task,
                text: "嗯".into(),
            },
            &Id,
        );
        assert_eq!(
            thinking_row(&c).map(|r| r.title.to_string()).as_deref(),
            Some("Planning…")
        );
        c.apply(&Event::TaskFinished { task, ok: true }, &Id);
        assert_eq!(
            thinking_row(&c).map(|r| r.status.to_string()).as_deref(),
            Some("done")
        );
    }

    #[test]
    fn an_answer_that_starts_over_replaces_what_was_shown() {
        let mut c = ChatModel::new(md);
        let task = TaskId::new();
        c.push_user("u1", "hi", &[]);
        for text in ["Half an ans", "wer"] {
            if text == "wer" {
                c.apply(&Event::AnswerRestarted { task }, &Id);
            }
            c.apply(
                &Event::AssistantDelta {
                    task,
                    text: text.into(),
                },
                &Id,
            );
        }
        c.flush();
        assert_eq!(c.len(), 2, "still one bubble");
        assert_eq!(c.items.row_data(1).unwrap().text, "wer");
    }

    #[test]
    fn deltas_stream_into_one_bubble_and_steps_split_bubbles() {
        let mut c = ChatModel::new(md);
        let task = TaskId::new();
        let step = StepId::new();
        c.push_user("u1", "hi", &[]);
        c.apply(
            &Event::AssistantDelta {
                task,
                text: "Hel".into(),
            },
            &Id,
        );
        c.apply(
            &Event::AssistantDelta {
                task,
                text: "lo".into(),
            },
            &Id,
        );
        c.flush();
        assert_eq!(c.len(), 2);
        let agent = c.items.row_data(1).unwrap();
        assert_eq!(agent.text, "Hello");
        assert!(agent.streaming);
        c.apply(
            &Event::ToolStarted {
                task,
                step,
                tool: "word.write_text".into(),
                title: "Write".into(),
            },
            &Id,
        );
        let closed = c.items.row_data(1).unwrap();
        assert!(!closed.streaming);
        assert_eq!(closed.blocks.row_count(), 1);
        c.apply(
            &Event::ToolProgress {
                step,
                done: 5,
                total: 10,
                note: String::new(),
            },
            &Id,
        );
        c.apply(
            &Event::StepFinished {
                step,
                status: StepStatus::Done,
                summary: "ok".into(),
                undoable: true,
            },
            &Id,
        );
        let s = c.item(&step_id(step)).unwrap();
        assert_eq!(
            (s.status.as_str(), s.app.as_str(), s.can_undo),
            ("done", "word", true)
        );
        assert!((s.progress - 1.0).abs() < f32::EPSILON);
        c.apply(
            &Event::AssistantDelta {
                task,
                text: "Done.".into(),
            },
            &Id,
        );
        assert_eq!(c.len(), 4, "text after a step opens a new bubble");
        c.apply(&Event::TaskFinished { task, ok: true }, &Id);
        assert!(!c.items.row_data(3).unwrap().streaming);
    }

    #[test]
    fn approval_plan_error_rows() {
        let mut c = ChatModel::new(md);
        let task = TaskId::new();
        c.apply(
            &Event::ApprovalRequested {
                request_id: 7,
                task,
                title: "Save".into(),
                detail: "overwrite a.docx".into(),
                risk: "save_file".into(),
            },
            &Id,
        );
        c.apply(
            &Event::PlanProposed {
                task,
                steps: vec!["a".into(), "b".into()],
            },
            &Id,
        );
        let err = oa_core::OaError {
            code: oa_core::error::ErrorCode::new(oa_core::error::ErrorDomain::Office, 12),
            message: "busy".into(),
        };
        c.apply(&Event::Error { error: err }, &Id);
        assert_eq!(c.item("approval-7").unwrap().status, "pending");
        assert_eq!(
            c.item("approval-7").unwrap().subtitle,
            "overwrite a.docx\nSaves a file",
            "the risk reads as words, not its code name"
        );
        assert_eq!(c.item(&format!("plan-{task}")).unwrap().plan_steps.row_count(), 2);
        let sys = c.items.row_data(2).unwrap();
        assert_eq!(sys.kind, "system");
        assert_eq!(sys.text, "busy", "untranslated error falls back to the message");
        assert!(sys.error_code.starts_with("OA-"));
        c.set_status("approval-7", "denied");
        assert_eq!(c.item("approval-7").unwrap().status, "denied");
    }

    #[test]
    fn copy_takes_the_answer_source_and_step_details() {
        let answer = ChatItem {
            kind: "agent".into(),
            text: "# 报告\n\n**要点**".into(),
            ..Default::default()
        };
        assert_eq!(super::copy_text(&answer).as_deref(), Some("# 报告\n\n**要点**"));
        let step = ChatItem {
            kind: "step".into(),
            title: "写入段落".into(),
            detail: "document.write · 120 字".into(),
            ..Default::default()
        };
        assert_eq!(
            super::copy_text(&step).as_deref(),
            Some("写入段落\ndocument.write · 120 字")
        );
        let empty = ChatItem {
            kind: "user".into(),
            text: "  ".into(),
            ..Default::default()
        };
        assert_eq!(super::copy_text(&empty), None);
    }
}
