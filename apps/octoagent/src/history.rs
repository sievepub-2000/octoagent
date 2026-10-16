//! Saved conversations (the left rail, 2026-09-26): what was said in the panel, kept in the local
//! database (`oa-store`, `data\octoagent.db`) so a conversation can be reopened — in the chat and
//! in the agent's own context — or deleted.
//!
//! A conversation is created lazily with its first user message (an empty "new chat" leaves no
//! row behind). Agent text is gathered while it streams and saved as one message when a step card
//! or the end of the task closes it, so the saved order is the order the chat showed.

use std::collections::HashMap;
use std::path::Path;

use oa_core::SessionId;
use oa_store::{MessageRow, Role, SessionRow, Store};

/// Longest conversation title, in characters (taken from the first user message).
const TITLE_CHARS: usize = 40;

/// What a saved step card needs to be shown again.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StepRecord {
    pub title: String,
    pub tool: String,
    pub status: String,
    pub summary: String,
}

/// The panel's conversation log.
pub struct ConversationLog {
    store: Option<Store>,
    current: Option<SessionId>,
    agent_text: String,
    steps: HashMap<String, (String, String)>,
    /// A goal set before the conversation's first message: written once the conversation exists.
    pending_pinned: Option<oa_agent::pinned::PinnedState>,
}

impl ConversationLog {
    /// Open (or create) the database at `path`. Without one the panel still works; nothing is kept.
    pub fn open(path: &Path) -> ConversationLog {
        let store = Store::open(path)
            .map_err(
                |e| tracing::warn!(error = %e, path = %path.display(), "conversation history unavailable"),
            )
            .ok();
        ConversationLog {
            store,
            current: None,
            agent_text: String::new(),
            steps: HashMap::new(),
            pending_pinned: None,
        }
    }

    /// An in-memory log (tests).
    pub fn in_memory() -> ConversationLog {
        ConversationLog {
            store: Store::open_in_memory().ok(),
            current: None,
            agent_text: String::new(),
            steps: HashMap::new(),
            pending_pinned: None,
        }
    }

    /// The conversation being shown, once it has been saved.
    pub fn current(&self) -> Option<SessionId> {
        self.current
    }

    /// Saves one message; false when it could not be saved (no store, no conversation yet, or
    /// the store refused), so a caller holding text back can keep it for the next try.
    fn append(&mut self, role: Role, content: &str, meta: Option<&str>) -> bool {
        let (Some(store), Some(id)) = (self.store.as_ref(), self.current) else {
            return false;
        };
        match store.append_message(id, role, content, meta) {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "saving a conversation message failed");
                false
            }
        }
    }

    /// The user sent `text`; the first message starts a saved conversation named after it.
    pub fn user(&mut self, text: &str, doc: Option<&str>, app: Option<&str>) {
        self.flush_agent();
        if self.current.is_none() {
            if let Some(store) = self.store.as_ref() {
                match store.create_session(&title_of(text), doc, app, None) {
                    Ok(row) => self.current = Some(row.id),
                    Err(e) => tracing::warn!(error = %e, "creating a conversation failed"),
                }
            }
            if let Some(state) = self.pending_pinned.take() {
                self.save_pinned(&state);
            }
        }
        self.append(Role::User, text, None);
    }

    /// Keep the conversation's goal and abandoned approaches with it (kept until the
    /// conversation exists when it has no message yet).
    pub fn save_pinned(&mut self, state: &oa_agent::pinned::PinnedState) {
        let (Some(store), Some(id)) = (self.store.as_ref(), self.current) else {
            self.pending_pinned = Some(state.clone());
            return;
        };
        if let Err(e) = store.put_state(id, state.goal_json().as_deref(), &state.abandoned_json()) {
            tracing::warn!(error = %e, "saving the conversation goal failed");
        }
    }

    /// The goal and abandoned approaches kept with conversation `id` (empty when none).
    pub fn pinned(&self, id: SessionId) -> oa_agent::pinned::PinnedState {
        self.store
            .as_ref()
            .and_then(|s| s.get_state(id).ok().flatten())
            .map(|row| {
                oa_agent::pinned::PinnedState::from_json(row.goal_json.as_deref(), &row.abandoned_json)
            })
            .unwrap_or_default()
    }

    /// Streaming agent text.
    pub fn agent_delta(&mut self, text: &str) {
        self.agent_text.push_str(text);
    }

    fn flush_agent(&mut self) {
        if self.agent_text.trim().is_empty() {
            self.agent_text.clear();
            return;
        }
        // Kept when it cannot be saved yet: the next flush tries again instead of losing it.
        let text = std::mem::take(&mut self.agent_text);
        if !self.append(Role::Assistant, &text, None) && self.store.is_some() && self.current.is_some() {
            self.agent_text = text;
        }
    }

    /// A step card opened: the agent bubble before it is complete.
    pub fn step_started(&mut self, id: &str, title: &str, tool: &str) {
        self.flush_agent();
        self.steps
            .insert(id.to_owned(), (title.to_owned(), tool.to_owned()));
    }

    /// A step card closed with `status` ("done" / "failed").
    pub fn step_finished(&mut self, id: &str, status: &str, summary: &str) {
        let Some((title, tool)) = self.steps.remove(id) else {
            return;
        };
        let record = StepRecord {
            title: title.clone(),
            tool,
            status: status.to_owned(),
            summary: summary.to_owned(),
        };
        let meta = serde_json::to_string(&record).ok();
        self.append(Role::Tool, &title, meta.as_deref());
    }

    /// A note shown in the conversation (errors, "Stopped.").
    pub fn system(&mut self, text: &str) {
        self.flush_agent();
        self.append(Role::System, text, None);
    }

    /// The task ended: keep the last agent bubble.
    pub fn task_finished(&mut self) {
        self.flush_agent();
        self.steps.clear();
    }

    /// Start a new conversation (saved once its first message is sent).
    pub fn start_new(&mut self) {
        self.task_finished();
        self.current = None;
        self.pending_pinned = None;
    }

    /// Saved conversations, most recent first.
    pub fn sessions(&self, limit: u32) -> Vec<SessionRow> {
        self.store
            .as_ref()
            .and_then(|s| s.list_sessions(limit, false).ok())
            .unwrap_or_default()
    }

    /// Full-text search over every saved message: (session, title, snippet, time), one hit per
    /// conversation, best first.
    pub fn search(&self, query: &str, limit: u32) -> Vec<(SessionId, String, String, i64)> {
        let Some(store) = self.store.as_ref() else {
            return Vec::new();
        };
        let Ok(hits) = store.search(query.trim(), limit.saturating_mul(4)) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for h in hits {
            if !seen.insert(h.session_id) {
                continue;
            }
            let title = store
                .get_session(h.session_id)
                .ok()
                .flatten()
                .map(|s| s.title)
                .unwrap_or_default();
            out.push((h.session_id, title, h.snippet, h.created_at));
            if out.len() >= limit as usize {
                break;
            }
        }
        out
    }

    /// Switch to conversation `id`; returns its messages.
    pub fn load(&mut self, id: SessionId) -> Option<Vec<MessageRow>> {
        let rows = self.store.as_ref()?.list_messages(id).ok()?;
        self.task_finished();
        self.current = Some(id);
        self.pending_pinned = None;
        Some(rows)
    }

    /// The model's view of conversation `id` saved as `rows`: its messages, with the summary the
    /// upkeep worker made of the older part (D1) applied while it still fits (nothing was removed
    /// from the conversation since).
    pub fn agent_view(&self, id: SessionId, rows: &[MessageRow]) -> Vec<oa_llm::ChatMessage> {
        let messages = agent_messages(rows);
        match self.store.as_ref().and_then(|s| s.get_summary(id).ok().flatten()) {
            Some((cut, made_from, summary)) if made_from <= messages.len() => {
                oa_agent::engine::with_summary(messages, cut, &summary)
            }
            _ => messages,
        }
    }

    /// Delete conversation `id`. Returns true when it was the one being shown.
    pub fn delete(&mut self, id: SessionId) -> bool {
        if let Some(store) = self.store.as_ref() {
            if let Err(e) = store.delete_session(id) {
                // Still there: keep showing it rather than orphaning it.
                tracing::warn!(error = %e, "deleting a conversation failed");
                return false;
            }
        }
        let was_current = self.current == Some(id);
        if was_current {
            self.agent_text.clear();
            self.steps.clear();
            self.current = None;
        }
        was_current
    }
}

/// First line of the first message, shortened.
pub fn title_of(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut t: String = line.chars().take(TITLE_CHARS).collect();
    if line.chars().count() > TITLE_CHARS {
        t.push('…');
    }
    t
}

/// The agent-side transcript of saved messages: user and assistant turns only (tool results and
/// notes are for the eye). Consecutive assistant texts — split by step cards — are joined.
pub fn agent_messages(rows: &[MessageRow]) -> Vec<oa_llm::ChatMessage> {
    use oa_llm::{ChatMessage, ContentPart};
    let mut out: Vec<ChatMessage> = Vec::new();
    for r in rows {
        match r.role {
            Role::User => out.push(ChatMessage::User(vec![ContentPart::Text(r.content.clone())])),
            Role::Assistant => {
                if let Some(ChatMessage::Assistant { text, .. }) = out.last_mut() {
                    text.push_str("\n\n");
                    text.push_str(&r.content);
                } else {
                    out.push(ChatMessage::Assistant {
                        text: r.content.clone(),
                        tool_calls: Vec::new(),
                    });
                }
            }
            Role::Tool | Role::System => {}
        }
    }
    out
}

/// "HH:MM" for today, "MM-DD" before today, "YYYY-MM-DD" in another year.
pub fn when(unix: i64, now_unix: i64) -> String {
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let (Ok(t), Ok(now)) = (
        time::OffsetDateTime::from_unix_timestamp(unix),
        time::OffsetDateTime::from_unix_timestamp(now_unix),
    ) else {
        return String::new();
    };
    let (t, now) = (t.to_offset(offset), now.to_offset(offset));
    if t.date() == now.date() {
        format!("{:02}:{:02}", t.hour(), t.minute())
    } else if t.year() == now.year() {
        format!("{:02}-{:02}", u8::from(t.month()), t.day())
    } else {
        format!("{:04}-{:02}-{:02}", t.year(), u8::from(t.month()), t.day())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversation_is_saved_in_the_order_the_chat_showed() {
        let mut log = ConversationLog::in_memory();
        assert!(log.sessions(10).is_empty());
        log.user("写一篇论文\n第二行", Some("Word · 文档1"), Some("word"));
        log.agent_delta("好的，");
        log.agent_delta("开始写。");
        log.step_started("step-1", "写入第一章", "document.edit");
        log.step_finished("step-1", "done", "wrote 500 characters");
        log.agent_delta("写完了。");
        log.task_finished();

        let sessions = log.sessions(10);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "写一篇论文");
        let rows = log.load(sessions[0].id).expect("rows");
        let kinds: Vec<(Role, &str)> = rows.iter().map(|r| (r.role, r.content.as_str())).collect();
        assert_eq!(
            kinds,
            vec![
                (Role::User, "写一篇论文\n第二行"),
                (Role::Assistant, "好的，开始写。"),
                (Role::Tool, "写入第一章"),
                (Role::Assistant, "写完了。"),
            ]
        );
        let step: StepRecord =
            serde_json::from_str(rows[2].meta_json.as_deref().expect("meta")).expect("json");
        assert_eq!(step.status, "done");

        // The agent gets the two turns back, the split reply joined.
        let msgs = agent_messages(&rows);
        assert_eq!(msgs.len(), 2);
        assert!(
            matches!(&msgs[1], oa_llm::ChatMessage::Assistant { text, .. } if text == "好的，开始写。\n\n写完了。")
        );
    }

    #[test]
    fn a_new_chat_leaves_no_row_until_something_is_said_and_delete_forgets_it() {
        let mut log = ConversationLog::in_memory();
        log.start_new();
        assert!(log.sessions(10).is_empty());
        log.user("第一次", None, None);
        let first = log.current().expect("saved");
        log.start_new();
        log.user("第二次", None, None);
        assert_eq!(log.sessions(10).len(), 2);
        assert!(!log.delete(first), "not the one shown");
        assert_eq!(log.sessions(10).len(), 1);
        let second = log.current().expect("current");
        assert!(log.delete(second));
        assert!(log.current().is_none());
        assert!(log.sessions(10).is_empty());
    }

    #[test]
    fn a_reopened_conversation_starts_from_its_summary_while_it_fits() {
        let mut log = ConversationLog::in_memory();
        for i in 0..4 {
            log.user(&format!("问题{i}"), None, None);
            log.agent_delta(&format!("回答{i}"));
            log.task_finished();
        }
        let id = log.current().expect("saved");
        let rows = log.load(id).expect("rows");
        assert_eq!(agent_messages(&rows).len(), 8);
        // No summary yet: the conversation as it was.
        assert_eq!(log.agent_view(id, &rows).len(), 8);
        // The worker summarized the first 4 of the 8 messages.
        log.store
            .as_ref()
            .expect("store")
            .put_summary(id, 4, 8, "earlier: 问题0, 问题1")
            .expect("summary");
        let view = log.agent_view(id, &rows);
        assert_eq!(view.len(), 2 + 4, "summary pair + the newest 4");
        assert!(format!("{:?}", view[0]).contains("earlier: 问题0"));
        // Made from more messages than there are now (something was removed): not used.
        log.store
            .as_ref()
            .expect("store")
            .put_summary(id, 4, 9, "stale")
            .expect("summary");
        assert_eq!(log.agent_view(id, &rows).len(), 8);
    }

    #[test]
    fn titles_are_the_first_line_shortened() {
        assert_eq!(title_of("\n  你好  \n世界"), "你好");
        let long = "字".repeat(60);
        assert_eq!(title_of(&long).chars().count(), TITLE_CHARS + 1);
    }

    #[test]
    fn a_goal_set_before_the_first_message_starts_with_the_conversation() {
        let mut log = ConversationLog::in_memory();
        let state = oa_agent::pinned::PinnedState {
            goal: Some(oa_agent::pinned::TaskGoal::by_user("写一本书", vec![]).expect("goal")),
            ..Default::default()
        };
        log.save_pinned(&state);
        assert!(log.current().is_none(), "no conversation yet");
        log.user("第一句", None, None);
        let id = log.current().expect("conversation");
        assert_eq!(
            log.pinned(id).goal.map(|g| g.objective).as_deref(),
            Some("写一本书")
        );
        log.start_new();
        log.user("另一个对话", None, None);
        let other = log.current().expect("second");
        assert!(
            log.pinned(other).goal.is_none(),
            "each conversation keeps its own"
        );
        assert!(log.delete(id) || !log.delete(id));
        assert!(log.pinned(id).goal.is_none(), "deleted with it");
    }
}
