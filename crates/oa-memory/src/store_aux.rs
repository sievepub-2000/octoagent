//! SQLite persistence for everything besides items: tombstones, topic counters, embeddings,
//! per-session extraction cursors and small metadata values.

use std::collections::HashMap;

use rusqlite::{OptionalExtension, Row, params, params_from_iter};

use crate::{
    MemoryError,
    model::{MemoryItem, MemoryKind, Millis, Tombstone, TopicStat, limits},
    store::Store,
    text,
};

/// Keys in `memory_meta`.
pub(crate) mod meta {
    pub(crate) const CONSOLIDATED_AT: &str = "consolidated_at";
    pub(crate) const FORCED_CONSOLIDATED_AT: &str = "forced_consolidated_at";
    pub(crate) const LAST_EXTRACTED_AT: &str = "last_extracted_at";
    /// Present when the user switched memory off (1) or on (0) themselves.
    pub(crate) const USER_ENABLED: &str = "user_enabled";
}

/// Position in a session's messages: everything at or before it has been read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cursor {
    pub at: Millis,
    pub id: String,
}

/// A session with messages awaiting distillation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingSession {
    pub(crate) session_id: String,
    pub(crate) cursor: Option<Cursor>,
}

/// Failed extractions of one range before it is skipped rather than retried.
const MAX_SEGMENT_FAILURES: i64 = 3;
/// Aliases kept per topic.
const MAX_ALIASES: usize = 12;

fn topic_from_row(row: &Row<'_>) -> rusqlite::Result<TopicStat> {
    let aliases: String = row.get(3)?;
    let hits: i64 = row.get(4)?;
    Ok(TopicStat {
        id: row.get(0)?,
        normalized_key: row.get(1)?,
        topic: row.get(2)?,
        aliases: serde_json::from_str(&aliases).unwrap_or_default(),
        hits: hits.max(0) as u32,
        last_seen_at: row.get(5)?,
        promoted_at: row.get(6)?,
    })
}

const TOPIC_COLUMNS: &str = "id, normalized_key, topic, aliases, hits, last_seen_at, promoted_at";

fn encode_vector(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn decode_vector(raw: &[u8]) -> Vec<f32> {
    raw.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn aliases_json(aliases: &[String]) -> String {
    serde_json::to_string(aliases).unwrap_or_else(|_| "[]".to_owned())
}

impl Store {
    // ----- tombstones --------------------------------------------------------------------

    pub(crate) fn add_tombstone(
        &self,
        topic: &str,
        fingerprint: &str,
        source_message: &str,
        now: Millis,
    ) -> Result<(), MemoryError> {
        if fingerprint.is_empty() {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO memory_tombstones (id, topic, fingerprint, source_message, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(fingerprint) DO NOTHING",
            params![
                uuid::Uuid::new_v4().to_string(),
                topic,
                fingerprint,
                source_message,
                now
            ],
        )?;
        self.conn.execute(
            "DELETE FROM memory_tombstones WHERE id NOT IN \
             (SELECT id FROM memory_tombstones ORDER BY created_at DESC, rowid DESC LIMIT ?1)",
            [limits::MAX_TOMBSTONES as i64],
        )?;
        Ok(())
    }

    pub(crate) fn tombstones(&self, limit: usize) -> Result<Vec<Tombstone>, MemoryError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT topic, fingerprint, source_message, created_at FROM memory_tombstones \
             ORDER BY created_at DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(Tombstone {
                topic: r.get(0)?,
                fingerprint: r.get(1)?,
                source_message: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn has_tombstone(&self, fingerprint: &str) -> Result<bool, MemoryError> {
        if fingerprint.is_empty() {
            return Ok(false);
        }
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memory_tombstones WHERE fingerprint = ?1",
            [fingerprint],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Whether a memory derived from `message` was rejected since `since`.
    pub(crate) fn has_tombstone_for_message(
        &self,
        message: &str,
        since: Millis,
    ) -> Result<bool, MemoryError> {
        if message.is_empty() {
            return Ok(false);
        }
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memory_tombstones WHERE source_message = ?1 AND created_at > ?2",
            params![message, since],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    // ----- topics ------------------------------------------------------------------------

    /// Counts one sighting of a subject, creating its row on first sight and recording
    /// `alias` when it is a new wording.
    pub(crate) fn bump_topic(
        &self,
        topic: &str,
        key: &str,
        alias: &str,
        now: Millis,
    ) -> Result<Option<TopicStat>, MemoryError> {
        if key.is_empty() {
            return Ok(None);
        }
        self.conn.execute(
            "INSERT INTO memory_topics (id, normalized_key, topic, aliases, hits, last_seen_at, created_at, updated_at) \
             VALUES (?1, ?2, ?3, '[]', 0, ?4, ?4, ?4) ON CONFLICT(normalized_key) DO NOTHING",
            params![uuid::Uuid::new_v4().to_string(), key, topic, now],
        )?;
        self.conn.execute(
            "UPDATE memory_topics SET hits = hits + 1, last_seen_at = ?1, updated_at = ?1 WHERE normalized_key = ?2",
            params![now, key],
        )?;
        let Some(mut stat) = self.topic_by_key(key)? else {
            return Ok(None);
        };
        if !alias.is_empty() && !stat.has_alias(alias) && text::topic_key(alias) != stat.normalized_key {
            stat.aliases.push(alias.to_owned());
            let excess = stat.aliases.len().saturating_sub(MAX_ALIASES);
            stat.aliases.drain(..excess);
            self.conn.execute(
                "UPDATE memory_topics SET aliases = ?1, updated_at = ?2 WHERE normalized_key = ?3",
                params![aliases_json(&stat.aliases), now, key],
            )?;
        }
        Ok(Some(stat))
    }

    /// Moves a subject to a better label; refuses when the new key is already taken.
    pub(crate) fn rename_topic(
        &self,
        old_key: &str,
        new_key: &str,
        label: &str,
        now: Millis,
    ) -> Result<bool, MemoryError> {
        if old_key.is_empty()
            || new_key.is_empty()
            || old_key == new_key
            || self.topic_by_key(new_key)?.is_some()
        {
            return Ok(false);
        }
        let Some(current) = self.topic_by_key(old_key)? else {
            return Ok(false);
        };
        let mut aliases: Vec<String> = current
            .aliases
            .iter()
            .filter(|a| text::topic_key(a) != new_key)
            .cloned()
            .collect();
        if !current.topic.is_empty()
            && !aliases
                .iter()
                .any(|a| text::topic_key(a) == text::topic_key(&current.topic))
        {
            aliases.push(current.topic.clone());
        }
        let excess = aliases.len().saturating_sub(MAX_ALIASES);
        aliases.drain(..excess);
        self.conn.execute(
            "UPDATE memory_topics SET topic = ?1, normalized_key = ?2, aliases = ?3, updated_at = ?4 WHERE normalized_key = ?5",
            params![label, new_key, aliases_json(&aliases), now, old_key],
        )?;
        Ok(true)
    }

    pub(crate) fn mark_topic_promoted(&self, key: &str, now: Millis) -> Result<(), MemoryError> {
        self.conn.execute(
            "UPDATE memory_topics SET promoted_at = ?1, updated_at = ?1 WHERE normalized_key = ?2",
            params![now, key],
        )?;
        Ok(())
    }

    pub(crate) fn topic_by_key(&self, key: &str) -> Result<Option<TopicStat>, MemoryError> {
        if key.is_empty() {
            return Ok(None);
        }
        let sql = format!("SELECT {TOPIC_COLUMNS} FROM memory_topics WHERE normalized_key = ?1");
        Ok(self.conn.query_row(&sql, [key], topic_from_row).optional()?)
    }

    pub(crate) fn topic_by_id(&self, id: &str) -> Result<Option<TopicStat>, MemoryError> {
        let sql = format!("SELECT {TOPIC_COLUMNS} FROM memory_topics WHERE id = ?1");
        Ok(self.conn.query_row(&sql, [id], topic_from_row).optional()?)
    }

    /// Most counted subjects first.
    pub(crate) fn top_topics(&self, limit: usize) -> Result<Vec<TopicStat>, MemoryError> {
        let sql = format!(
            "SELECT {TOPIC_COLUMNS} FROM memory_topics ORDER BY hits DESC, last_seen_at DESC, rowid DESC LIMIT ?1"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([limit as i64], topic_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn unpromoted_topics(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<TopicStat>, u64), MemoryError> {
        let total: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memory_topics WHERE promoted_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        let sql = format!(
            "SELECT {TOPIC_COLUMNS} FROM memory_topics WHERE promoted_at IS NULL \
             ORDER BY hits DESC, last_seen_at DESC, rowid DESC LIMIT ?1 OFFSET ?2"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![limit.max(1) as i64, offset as i64], topic_from_row)?;
        Ok((rows.collect::<Result<_, _>>()?, total.max(0) as u64))
    }

    pub(crate) fn delete_topic(&self, id: &str) -> Result<(), MemoryError> {
        self.conn
            .execute("DELETE FROM memory_topics WHERE id = ?1", [id])?;
        Ok(())
    }

    pub(crate) fn delete_all_topics(&self) -> Result<(), MemoryError> {
        self.conn.execute("DELETE FROM memory_topics", [])?;
        Ok(())
    }

    // ----- embeddings --------------------------------------------------------------------

    /// Stores a vector unless the item was edited (or removed) since `source_content` was read.
    pub(crate) fn upsert_embedding(
        &self,
        item_id: &str,
        source_content: &str,
        model: &str,
        vector: &[f32],
        now: Millis,
    ) -> Result<(), MemoryError> {
        self.conn.execute(
            "INSERT INTO memory_embeddings (item_id, model, dims, vector, updated_at) \
             SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS (SELECT 1 FROM memory_items WHERE id = ?1 AND content = ?6) \
             ON CONFLICT(item_id) DO UPDATE SET model = excluded.model, dims = excluded.dims, \
             vector = excluded.vector, updated_at = excluded.updated_at",
            params![item_id, model, vector.len() as i64, encode_vector(vector), now, source_content],
        )?;
        Ok(())
    }

    pub(crate) fn delete_embedding(&self, item_id: &str) -> Result<(), MemoryError> {
        self.conn
            .execute("DELETE FROM memory_embeddings WHERE item_id = ?1", [item_id])?;
        Ok(())
    }

    /// Stored vectors of `ids` produced by `model`.
    pub(crate) fn embeddings_for(
        &self,
        ids: &[String],
        model: &str,
    ) -> Result<HashMap<String, Vec<f32>>, MemoryError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let sql = format!(
            "SELECT item_id, vector FROM memory_embeddings WHERE model = ?1 AND item_id IN ({})",
            (2..2 + ids.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut values: Vec<rusqlite::types::Value> = vec![model.to_owned().into()];
        values.extend(ids.iter().cloned().map(Into::into));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), |r| {
            let raw: Vec<u8> = r.get(1)?;
            Ok((r.get::<_, String>(0)?, decode_vector(&raw)))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Active, unexpired items of `kinds` with a vector from `model`, for similarity search.
    pub(crate) fn embedded_items(
        &self,
        kinds: &[MemoryKind],
        model: &str,
        now: Millis,
    ) -> Result<Vec<(MemoryItem, Vec<f32>)>, MemoryError> {
        let items = self.list_active_by_kinds(kinds, limits::MAX_MAX_ITEMS, now)?;
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        let mut vectors = self.embeddings_for(&ids, model)?;
        Ok(items
            .into_iter()
            .filter_map(|i| vectors.remove(&i.id).map(|v| (i, v)))
            .collect())
    }

    /// Live items without a vector from `model`, most important first.
    pub(crate) fn missing_embeddings(
        &self,
        model: &str,
        limit: usize,
        now: Millis,
    ) -> Result<Vec<MemoryItem>, MemoryError> {
        let items = self.list_active_by_kinds(&MemoryKind::ALL, limits::MAX_MAX_ITEMS, now)?;
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        let have = self.embeddings_for(&ids, model)?;
        Ok(items
            .into_iter()
            .filter(|i| !have.contains_key(&i.id))
            .take(limit)
            .collect())
    }

    // ----- extraction progress -----------------------------------------------------------

    /// Marks a session as having unread messages.
    pub(crate) fn enqueue_session(&self, session_id: &str, now: Millis) -> Result<(), MemoryError> {
        self.conn.execute(
            "INSERT INTO memory_sessions (session_id, pending, updated_at) VALUES (?1, 1, ?2) \
             ON CONFLICT(session_id) DO UPDATE SET pending = 1, updated_at = excluded.updated_at",
            params![session_id, now],
        )?;
        Ok(())
    }

    pub(crate) fn pending_sessions(&self, limit: usize) -> Result<Vec<PendingSession>, MemoryError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT session_id, cursor_at, cursor_id FROM memory_sessions WHERE pending = 1 \
             ORDER BY updated_at, session_id LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            let at: Option<Millis> = r.get(1)?;
            let id: String = r.get(2)?;
            Ok(PendingSession {
                session_id: r.get(0)?,
                cursor: at.map(|at| Cursor { at, id }),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn has_pending_sessions(&self) -> Result<bool, MemoryError> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memory_sessions WHERE pending = 1",
            [],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Advances a session's cursor; `done` clears its pending flag.
    pub(crate) fn checkpoint(
        &self,
        session_id: &str,
        cursor: &Cursor,
        done: bool,
        now: Millis,
    ) -> Result<(), MemoryError> {
        self.conn.execute(
            "UPDATE memory_sessions SET cursor_at = ?1, cursor_id = ?2, pending = CASE WHEN ?3 THEN 0 ELSE pending END, \
             failures = 0, updated_at = ?4 WHERE session_id = ?5",
            params![cursor.at, cursor.id, done, now, session_id],
        )?;
        Ok(())
    }

    /// Nothing left to read in this session.
    pub(crate) fn set_session_done(&self, session_id: &str, now: Millis) -> Result<(), MemoryError> {
        self.conn.execute(
            "UPDATE memory_sessions SET pending = 0, updated_at = ?1 WHERE session_id = ?2",
            params![now, session_id],
        )?;
        Ok(())
    }

    /// Records a failed range; returns whether it has failed often enough to be skipped.
    pub(crate) fn record_failure(&self, session_id: &str, now: Millis) -> Result<bool, MemoryError> {
        self.conn.execute(
            "UPDATE memory_sessions SET failures = failures + 1, updated_at = ?1 WHERE session_id = ?2",
            params![now, session_id],
        )?;
        let failures: i64 = self
            .conn
            .query_row(
                "SELECT failures FROM memory_sessions WHERE session_id = ?1",
                [session_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(failures >= MAX_SEGMENT_FAILURES)
    }

    pub(crate) fn clear_sessions(&self) -> Result<(), MemoryError> {
        self.conn.execute("UPDATE memory_sessions SET pending = 0", [])?;
        Ok(())
    }

    // ----- metadata ----------------------------------------------------------------------

    pub(crate) fn meta(&self, key: &str) -> Result<Option<i64>, MemoryError> {
        Ok(self
            .conn
            .query_row("SELECT value FROM memory_meta WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub(crate) fn set_meta(&self, key: &str, value: i64) -> Result<(), MemoryError> {
        self.conn.execute(
            "INSERT INTO memory_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_round_trip() {
        let v = vec![0.5f32, -1.25, 3.0];
        assert_eq!(decode_vector(&encode_vector(&v)), v);
    }

    #[test]
    fn tombstones_are_unique_and_bounded() {
        let store = Store::open_in_memory().unwrap();
        store.add_tombstone("t", "fp", "m1", 1).unwrap();
        store.add_tombstone("t", "fp", "m2", 2).unwrap();
        assert_eq!(store.tombstones(10).unwrap().len(), 1);
        for i in 0..(limits::MAX_TOMBSTONES + 20) {
            store
                .add_tombstone("t", &format!("fp{i}"), "", 10 + i as i64)
                .unwrap();
        }
        assert_eq!(store.tombstones(10_000).unwrap().len(), limits::MAX_TOMBSTONES);
        assert!(
            store
                .has_tombstone(&format!("fp{}", limits::MAX_TOMBSTONES + 19))
                .unwrap()
        );
        assert!(!store.has_tombstone("fp0").unwrap(), "oldest dropped first");
    }

    #[test]
    fn topics_count_and_keep_aliases() {
        let store = Store::open_in_memory().unwrap();
        store.bump_topic("门店排班管理", "门店排班管理", "", 1).unwrap();
        let stat = store
            .bump_topic("门店排班管理", "门店排班管理", "店员班次安排", 2)
            .unwrap()
            .unwrap();
        assert_eq!(stat.hits, 2);
        assert_eq!(stat.aliases, ["店员班次安排"]);
        assert!(
            store
                .rename_topic("门店排班管理", "连锁门店排班管理", "连锁门店排班管理", 3)
                .unwrap()
        );
        let renamed = store.topic_by_key("连锁门店排班管理").unwrap().unwrap();
        assert_eq!(renamed.hits, 2);
        assert!(renamed.aliases.contains(&"门店排班管理".to_owned()));
    }

    #[test]
    fn session_cursor_and_failures() {
        let store = Store::open_in_memory().unwrap();
        store.enqueue_session("s1", 1).unwrap();
        assert_eq!(store.pending_sessions(10).unwrap()[0].cursor, None);
        assert!(!store.record_failure("s1", 2).unwrap());
        assert!(!store.record_failure("s1", 3).unwrap());
        assert!(store.record_failure("s1", 4).unwrap());
        let cursor = Cursor {
            at: 5,
            id: "m5".into(),
        };
        store.checkpoint("s1", &cursor, true, 6).unwrap();
        assert!(!store.has_pending_sessions().unwrap());
        store.enqueue_session("s1", 7).unwrap();
        assert_eq!(store.pending_sessions(10).unwrap()[0].cursor, Some(cursor));
    }
}
