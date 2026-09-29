//! Long-term memory in the app (W1 / C5): the settings mapping and the conversation log as the
//! transcript memory distils from.

use std::path::Path;
use std::sync::Mutex;

use oa_core::SessionId;
use oa_core::settings::{MemoryWriteMode, Settings};
use oa_memory::{Cursor, MemoryConfig, Millis, Transcript, TranscriptMessage, WriteMode};
use oa_store::{Role, Store};

/// The memory configuration for `settings`, or `None` when memory is off.
pub fn memory_config(settings: &Settings) -> Option<MemoryConfig> {
    let m = &settings.memory;
    m.enabled.then(|| MemoryConfig {
        write_mode: match m.write_mode {
            MemoryWriteMode::ExplicitOnly => WriteMode::ExplicitOnly,
            MemoryWriteMode::Auto => WriteMode::Auto,
        },
        confirm_extracted: m.confirm_extracted,
        learning: m.learning,
        ..MemoryConfig::default()
    })
}

/// The saved conversations (`data\octoagent.db`, see [`crate::history`]) read as transcripts.
/// Messages are ordered by time, then by their per-conversation sequence number, which is the
/// message id memory sees (zero-padded so it also sorts as text).
pub struct StoreTranscript(Mutex<Store>);

impl StoreTranscript {
    /// Opens its own connection to the conversation database.
    pub fn open(path: &Path) -> Result<Self, String> {
        Store::open(path)
            .map(|s| Self(Mutex::new(s)))
            .map_err(|e| e.to_string())
    }

    #[cfg(test)]
    fn with(store: Store) -> Self {
        Self(Mutex::new(store))
    }

    fn messages(&self, session: &str) -> Result<Vec<TranscriptMessage>, String> {
        let id: SessionId = session.parse().map_err(|e| format!("session {session}: {e}"))?;
        let rows = self
            .0
            .lock()
            .map_err(|_| "conversation store unavailable".to_owned())?
            .list_messages(id)
            .map_err(|e| e.to_string())?;
        let mut out: Vec<TranscriptMessage> = rows
            .into_iter()
            .filter(|r| matches!(r.role, Role::User | Role::Assistant))
            .map(|r| TranscriptMessage {
                id: format!("{:010}", r.seq),
                from_user: r.role == Role::User,
                content: r.content,
                at: r.created_at.saturating_mul(1000) as Millis,
            })
            .collect();
        out.sort_by(|a, b| (a.at, &a.id).cmp(&(b.at, &b.id)));
        Ok(out)
    }
}

impl Transcript for StoreTranscript {
    fn messages_after(
        &self,
        session: &str,
        after: Option<&Cursor>,
        limit: usize,
    ) -> Result<Vec<TranscriptMessage>, String> {
        Ok(self
            .messages(session)?
            .into_iter()
            .filter(|m| after.is_none_or(|c| (m.at, m.id.as_str()) > (c.at, c.id.as_str())))
            .take(limit)
            .collect())
    }

    fn user_messages_before(
        &self,
        session: &str,
        at: Millis,
        limit: usize,
    ) -> Result<Vec<TranscriptMessage>, String> {
        let before: Vec<TranscriptMessage> = self
            .messages(session)?
            .into_iter()
            .filter(|m| m.from_user && m.at < at)
            .collect();
        Ok(before[before.len().saturating_sub(limit)..].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_on_and_explicit_only_by_default() {
        let mut settings = Settings::default();
        let cfg = memory_config(&settings).expect("on by default");
        assert_eq!(cfg.write_mode, WriteMode::ExplicitOnly);
        assert!(cfg.confirm_extracted);
        settings.memory.write_mode = MemoryWriteMode::Auto;
        assert_eq!(
            memory_config(&settings).map(|c| c.write_mode),
            Some(WriteMode::Auto)
        );
        settings.memory.enabled = false;
        assert!(memory_config(&settings).is_none());
    }

    #[test]
    fn the_conversation_log_reads_as_a_transcript() {
        let store = Store::open_in_memory().unwrap();
        let session = store.create_session("t", None, None, None).unwrap().id;
        for (role, text) in [
            (Role::User, "我在做医疗影像"),
            (Role::Assistant, "好的"),
            (Role::User, "记住我用 Go"),
        ] {
            store.append_message(session, role, text, None).unwrap();
        }
        let t = StoreTranscript::with(store);
        let s = session.to_string();
        let all = t.messages_after(&s, None, 10).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all[0].from_user && !all[1].from_user);
        let cursor = Cursor {
            at: all[0].at,
            id: all[0].id.clone(),
        };
        let rest = t.messages_after(&s, Some(&cursor), 10).unwrap();
        assert_eq!(
            rest.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            ["好的", "记住我用 Go"]
        );
        let users = t.user_messages_before(&s, all[2].at + 1, 1).unwrap();
        assert_eq!(users.len(), 1);
        assert!(t.messages_after("not-a-session", None, 10).is_err());
    }
}
