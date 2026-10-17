//! OctoAgent local database: sessions, messages, tool calls, snapshots, usage,
//! full-text search (design doc §14.2).
//!
//! Single SQLite connection in WAL mode with foreign keys on. [`Store`] is
//! intentionally `!Sync`: wrap it in a `Mutex` or own it on one thread.

mod error;
mod migrations;

pub use error::StoreError;

use oa_core::{SessionId, StepId};
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

/// Who wrote a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The user.
    User,
    /// The assistant (model output).
    Assistant,
    /// A tool result.
    Tool,
    /// A system note.
    System,
}

impl Role {
    /// The stable text stored in the database.
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
            Self::System => "system",
        }
    }

    /// Parse back the stored text.
    fn parse(s: &str) -> Result<Self, StoreError> {
        match s {
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            "tool" => Ok(Self::Tool),
            "system" => Ok(Self::System),
            other => Err(StoreError::Corrupt(format!("unknown role: {other}"))),
        }
    }
}

/// One row of `sessions`.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    /// Session id.
    pub id: SessionId,
    /// Display title.
    pub title: String,
    /// Document this session is bound to, if any.
    pub doc_key: Option<String>,
    /// Host application (word / excel / …).
    pub app: Option<String>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last activity, Unix seconds.
    pub updated_at: i64,
    /// Pinned sessions sort first and survive old-data purges.
    pub pinned: bool,
    /// Model profile override.
    pub model_profile: Option<String>,
    /// Archived sessions are hidden from the default list.
    pub archived: bool,
}

/// One row of `messages`.
#[derive(Clone, Debug, PartialEq)]
pub struct MessageRow {
    /// Message id.
    pub id: Uuid,
    /// Owning session.
    pub session_id: SessionId,
    /// Per-session sequence number, starting at 1.
    pub seq: i64,
    /// Author role.
    pub role: Role,
    /// Message text.
    pub content: String,
    /// Optional structured metadata (JSON).
    pub meta_json: Option<String>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
}

/// One row of `tool_calls`.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCallRow {
    /// Step id (the unit of undo).
    pub id: StepId,
    /// Message this call is attached to.
    pub message_id: Uuid,
    /// Tool name.
    pub tool: String,
    /// Arguments (JSON).
    pub args_json: String,
    /// Risk tier at dispatch time.
    pub risk: String,
    /// Lifecycle status (running / done / failed / undone …).
    pub status: String,
    /// Result payload (JSON), once finished.
    pub result_json: Option<String>,
    /// Token enabling undo, if undoable.
    pub undo_token: Option<String>,
    /// Start time, Unix seconds.
    pub started_at: i64,
    /// Finish time, Unix seconds.
    pub finished_at: Option<i64>,
}

/// One search result.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// Session containing the hit.
    pub session_id: SessionId,
    /// The matching message.
    pub message_id: Uuid,
    /// Short excerpt around the match.
    pub snippet: String,
    /// Message creation time, Unix seconds.
    pub created_at: i64,
}

/// Aggregated model usage over a time window.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UsageTotals {
    /// Number of recorded requests.
    pub requests: i64,
    /// Sum of prompt tokens.
    pub prompt_tokens: i64,
    /// Sum of completion tokens.
    pub completion_tokens: i64,
    /// Mean time-to-first-token in milliseconds (0.0 when no request recorded one).
    pub avg_ttft_ms: f64,
}

/// Current Unix time in seconds.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Local database handle: one connection, WAL mode, foreign keys on.
/// Not `Sync`: wrap in a `Mutex` or own it on one thread.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (creating if needed) the database at `path` and run migrations to
    /// the latest version.
    pub fn open(path: &std::path::Path) -> Result<Store, StoreError> {
        let conn = Connection::open(path)?;
        Self::from_connection(conn)
    }

    /// Open an ephemeral in-memory database (tests).
    pub fn open_in_memory() -> Result<Store, StoreError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Store, StoreError> {
        // Other processes (the guard's upkeep worker, its health check) use the same file.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // WAL is safe with fewer syncs, and its file is cut back after checkpoints.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "journal_size_limit", 4_194_304)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let ms = migrations::migrations();
        // rusqlite 0.40 `Connection` methods all take `&self` and the type is
        // neither `Clone` nor exposes its raw handle, while
        // `Migrations::to_latest` demands `&mut Connection`. Bind the
        // connection mutably in a temporary so the migration can run, then move
        // it back into the (immutable) `Store` field.
        let mut tmp = conn;
        ms.to_latest(&mut tmp)?;
        let conn = tmp;
        Ok(Store { conn })
    }

    /// The schema version currently applied (number of migrations applied).
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        let v: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        Ok(v)
    }

    // ---------------------------------------------------------------- sessions

    /// Create a new session and return its row.
    pub fn create_session(
        &self,
        title: &str,
        doc_key: Option<&str>,
        app: Option<&str>,
        model_profile: Option<&str>,
    ) -> Result<SessionRow, StoreError> {
        let id = SessionId::new();
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO sessions (id, title, doc_key, app, created_at, updated_at, pinned, model_profile, archived)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, 0, ?6, 0)",
            params![id.to_string(), title, doc_key, app, now, model_profile],
        )?;
        self.get_session(id)?
            .ok_or_else(|| StoreError::Corrupt("session vanished right after insert".into()))
    }

    /// Fetch one session by id.
    pub fn get_session(&self, id: SessionId) -> Result<Option<SessionRow>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, title, doc_key, app, created_at, updated_at, pinned, model_profile, archived
                 FROM sessions WHERE id = ?1",
                params![id.to_string()],
                session_from_row,
            )
            .optional()?;
        Ok(row)
    }

    /// List sessions: pinned first, then by `updated_at` descending.
    pub fn list_sessions(&self, limit: u32, include_archived: bool) -> Result<Vec<SessionRow>, StoreError> {
        let where_clause = if include_archived {
            ""
        } else {
            "WHERE archived = 0"
        };
        let sql = format!(
            "SELECT id, title, doc_key, app, created_at, updated_at, pinned, model_profile, archived
             FROM sessions {where_clause}
             ORDER BY pinned DESC, updated_at DESC LIMIT ?1"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![limit], session_from_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(StoreError::from)
    }

    /// The most recently updated session bound to `doc_key`.
    pub fn latest_session_for_doc(&self, doc_key: &str) -> Result<Option<SessionRow>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, title, doc_key, app, created_at, updated_at, pinned, model_profile, archived
                 FROM sessions WHERE doc_key = ?1 ORDER BY updated_at DESC LIMIT 1",
                params![doc_key],
                session_from_row,
            )
            .optional()?;
        Ok(row)
    }

    /// Rename a session (also bumps `updated_at`).
    pub fn rename_session(&self, id: SessionId, title: &str) -> Result<(), StoreError> {
        self.touch_session(id)?;
        let n = self.conn.execute(
            "UPDATE sessions SET title = ?2 WHERE id = ?1",
            params![id.to_string(), title],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Pin or unpin a session.
    pub fn set_pinned(&self, id: SessionId, pinned: bool) -> Result<(), StoreError> {
        let n = self.conn.execute(
            "UPDATE sessions SET pinned = ?2 WHERE id = ?1",
            params![id.to_string(), i64::from(pinned)],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Delete a session; messages, tool calls and snapshots cascade.
    pub fn delete_session(&self, id: SessionId) -> Result<(), StoreError> {
        let n = self
            .conn
            .execute("DELETE FROM sessions WHERE id = ?1", params![id.to_string()])?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Keep the summary of the first `cut` model messages of a conversation that had `messages`
    /// model messages when it was made (D1).
    pub fn put_summary(
        &self,
        id: SessionId,
        cut: usize,
        messages: usize,
        summary: &str,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO session_summaries (session_id, cut, messages, summary, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(session_id) DO UPDATE SET cut = ?2, messages = ?3, summary = ?4, created_at = ?5",
            params![
                id.to_string(),
                i64::try_from(cut).unwrap_or(i64::MAX),
                i64::try_from(messages).unwrap_or(i64::MAX),
                summary,
                now_unix()
            ],
        )?;
        Ok(())
    }

    /// The summary of a conversation: (cut, messages it was made from, text).
    pub fn get_summary(&self, id: SessionId) -> Result<Option<(usize, usize, String)>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT cut, messages, summary FROM session_summaries WHERE session_id = ?1",
                params![id.to_string()],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?;
        Ok(row.map(|(cut, messages, text)| {
            (
                usize::try_from(cut).unwrap_or(0),
                usize::try_from(messages).unwrap_or(0),
                text,
            )
        }))
    }

    /// Keep the pinned state of a conversation (S6): its goal and abandoned approaches, as JSON.
    pub fn put_state(
        &self,
        id: SessionId,
        goal_json: Option<&str>,
        abandoned_json: &str,
    ) -> Result<(), StoreError> {
        if self.get_session(id)?.is_none() {
            return Err(StoreError::NotFound);
        }
        self.conn.execute(
            "INSERT INTO session_state (session_id, goal_json, abandoned_json, updated_at) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(session_id) DO UPDATE SET goal_json = ?2, abandoned_json = ?3, updated_at = ?4",
            params![id.to_string(), goal_json, abandoned_json, now_unix()],
        )?;
        Ok(())
    }

    /// The pinned state of a conversation, if one was kept.
    pub fn get_state(&self, id: SessionId) -> Result<Option<SessionStateRow>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT goal_json, abandoned_json, updated_at FROM session_state WHERE session_id = ?1",
                params![id.to_string()],
                |r| {
                    Ok(SessionStateRow {
                        goal_json: r.get(0)?,
                        abandoned_json: r.get(1)?,
                        updated_at: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    fn touch_session(&self, id: SessionId) -> Result<(), StoreError> {
        let n = self.conn.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![id.to_string(), now_unix()],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    // ---------------------------------------------------------------- messages

    /// Append a message; `seq` auto-increments per session and the session's
    /// `updated_at` is refreshed.
    pub fn append_message(
        &self,
        session: SessionId,
        role: Role,
        content: &str,
        meta_json: Option<&str>,
    ) -> Result<MessageRow, StoreError> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ?1",
                params![session.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StoreError::NotFound);
        }
        let id = Uuid::now_v7();
        let now = now_unix();
        let tx = self.conn.unchecked_transaction()?;
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?1",
            params![session.to_string()],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO messages (id, session_id, seq, role, content, meta_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id.to_string(),
                session.to_string(),
                seq,
                role.as_str(),
                content,
                meta_json,
                now
            ],
        )?;
        tx.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![session.to_string(), now],
        )?;
        tx.commit()?;
        Ok(MessageRow {
            id,
            session_id: session,
            seq,
            role,
            content: content.to_string(),
            meta_json: meta_json.map(str::to_string),
            created_at: now,
        })
    }

    /// All messages of a session, ordered by `seq`.
    pub fn list_messages(&self, session: SessionId) -> Result<Vec<MessageRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, seq, role, content, meta_json, created_at
             FROM messages WHERE session_id = ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![session.to_string()], message_from_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(StoreError::from)
    }

    // ------------------------------------------------------------- tool calls

    /// Insert a tool call row (in its initial state).
    pub fn insert_tool_call(&self, row: &ToolCallRow) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO tool_calls (id, message_id, tool, args_json, risk, status, result_json, undo_token, started_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                row.id.to_string(),
                row.message_id.to_string(),
                row.tool,
                row.args_json,
                row.risk,
                row.status,
                row.result_json,
                row.undo_token,
                row.started_at,
                row.finished_at
            ],
        )?;
        Ok(())
    }

    /// Mark a tool call finished with its final status and result.
    pub fn finish_tool_call(
        &self,
        id: StepId,
        status: &str,
        result_json: Option<&str>,
        undo_token: Option<&str>,
    ) -> Result<(), StoreError> {
        let n = self.conn.execute(
            "UPDATE tool_calls SET status = ?2, result_json = ?3, undo_token = ?4, finished_at = ?5 WHERE id = ?1",
            params![id.to_string(), status, result_json, undo_token, now_unix()],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Tool calls attached to a message, ordered by start time then id.
    pub fn tool_calls_for_message(&self, message_id: Uuid) -> Result<Vec<ToolCallRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, message_id, tool, args_json, risk, status, result_json, undo_token, started_at, finished_at
             FROM tool_calls WHERE message_id = ?1 ORDER BY started_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![message_id.to_string()], tool_call_from_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(StoreError::from)
    }

    // -------------------------------------------------------------- snapshots

    /// Store a snapshot; `payload` is already compressed by the caller.
    /// Returns the snapshot id.
    pub fn put_snapshot(
        &self,
        tool_call: StepId,
        kind: &str,
        doc_key: &str,
        payload: &[u8],
        ttl_secs: i64,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        let now = now_unix();
        let n = self.conn.execute(
            "INSERT INTO snapshots (id, tool_call_id, kind, doc_key, payload, bytes, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id.to_string(),
                tool_call.to_string(),
                kind,
                doc_key,
                payload,
                payload.len() as i64,
                now,
                now.saturating_add(ttl_secs)
            ],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(id)
    }

    /// Load a snapshot payload by id.
    pub fn get_snapshot(&self, id: Uuid) -> Result<Option<Vec<u8>>, StoreError> {
        let payload = self
            .conn
            .query_row(
                "SELECT payload FROM snapshots WHERE id = ?1",
                params![id.to_string()],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()?;
        Ok(payload)
    }

    /// Delete snapshots that expired at or before `now`; returns how many.
    pub fn purge_expired(&self, now: i64) -> Result<usize, StoreError> {
        let n = self
            .conn
            .execute("DELETE FROM snapshots WHERE expires_at <= ?1", params![now])?;
        Ok(n)
    }

    /// Delete sessions whose last activity is older than `cutoff` (pinned
    /// sessions are kept). Cascades to messages/tool calls/snapshots.
    pub fn purge_sessions_older_than(&self, cutoff: i64) -> Result<usize, StoreError> {
        let n = self.conn.execute(
            "DELETE FROM sessions WHERE updated_at < ?1 AND pinned = 0",
            params![cutoff],
        )?;
        Ok(n)
    }

    // ------------------------------------------------------------------ usage

    /// Record one model request's token/timing counters.
    pub fn record_usage(
        &self,
        profile: &str,
        prompt: i64,
        completion: i64,
        ttft_ms: i64,
        total_ms: i64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO usage (profile, prompt_tokens, completion_tokens, ttft_ms, total_ms, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![profile, prompt, completion, ttft_ms, total_ms, now_unix()],
        )?;
        Ok(())
    }

    /// Totals since `since` (Unix seconds), optionally for one profile.
    pub fn usage_totals(&self, profile: Option<&str>, since: i64) -> Result<UsageTotals, StoreError> {
        let sql = match profile {
            Some(_) => {
                "SELECT COUNT(*), COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0),
                        COALESCE(AVG(ttft_ms), 0.0)
                 FROM usage WHERE created_at >= ?1 AND profile = ?2"
            }
            None => {
                "SELECT COUNT(*), COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0),
                        COALESCE(AVG(ttft_ms), 0.0)
                 FROM usage WHERE created_at >= ?1"
            }
        };
        let (requests, prompt_tokens, completion_tokens, avg_ttft_ms): (i64, i64, i64, f64) = match profile {
            Some(p) => self.conn.query_row(sql, params![since, p], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?,
            None => self.conn.query_row(sql, params![since], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?,
        };
        Ok(UsageTotals {
            requests,
            prompt_tokens,
            completion_tokens,
            avg_ttft_ms,
        })
    }

    // ----------------------------------------------------------------- search

    /// Full-text search over message content.
    ///
    /// Uses FTS5 with the trigram tokenizer (works for Chinese substrings);
    /// queries shorter than 3 characters fall back to `LIKE`.
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<SearchHit>, StoreError> {
        // FTS5's default tokenizer keeps a run of CJK characters as one token, so a Chinese word
        // inside a sentence never matches a phrase query: those go through LIKE.
        if query.chars().count() < 3 || !query.is_ascii() {
            return self.search_like(query, limit);
        }
        // Quote the query as a single FTS5 string phrase so operators are literal.
        let phrase = format!("\"{}\"", query.replace('"', "\"\""));
        let mut stmt = self.conn.prepare(
            "SELECT m.session_id, m.id, m.created_at,
                    snippet(messages_fts, 0, '', '', ' … ', 12)
             FROM messages_fts
             JOIN messages m ON m.rowid = messages_fts.rowid
             WHERE messages_fts MATCH ?1
             ORDER BY rank LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![phrase, limit], |r| {
            Ok(SearchHit {
                session_id: SessionId(
                    r.get::<_, String>(0)?
                        .parse()
                        .map_err(|e| bad_text(0, "invalid session id", e))?,
                ),
                message_id: r
                    .get::<_, String>(1)?
                    .parse()
                    .map_err(|e| bad_text(1, "invalid message id", e))?,
                snippet: r.get(3)?,
                created_at: r.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(StoreError::from)
    }

    fn search_like(&self, query: &str, limit: u32) -> Result<Vec<SearchHit>, StoreError> {
        let pattern = format!("%{}%", escape_like(query));
        let mut stmt = self.conn.prepare(
            // ?1 = raw query (for the snippet offset), ?2 = LIKE pattern, ?3 = limit
            "SELECT session_id, id, created_at, substr(content, max(1, instr(content, ?1) - 10), 60)
             FROM messages WHERE content LIKE ?2 ESCAPE '\\' ORDER BY created_at DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![query, pattern, limit], |r| {
            Ok(SearchHit {
                session_id: SessionId(
                    r.get::<_, String>(0)?
                        .parse()
                        .map_err(|e| bad_text(0, "invalid session id", e))?,
                ),
                message_id: r
                    .get::<_, String>(1)?
                    .parse()
                    .map_err(|e| bad_text(1, "invalid message id", e))?,
                snippet: r.get(3)?,
                created_at: r.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(StoreError::from)
    }

    /// Delete every row (sessions, messages, tool calls, snapshots, approvals,
    /// usage). The schema itself is kept.
    pub fn clear_all(&self) -> Result<(), StoreError> {
        // One transaction: a failure part-way must not leave a half-cleared history.
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(
            "DELETE FROM snapshots;
             DELETE FROM session_summaries;
             DELETE FROM session_state;
             DELETE FROM tool_calls;
             DELETE FROM messages;
             DELETE FROM approvals;
             DELETE FROM usage;
             DELETE FROM sessions;
             INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');",
        )?;
        tx.commit()?;
        Ok(())
    }
}

/// The pinned state of one conversation, as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionStateRow {
    pub goal_json: Option<String>,
    pub abandoned_json: String,
    pub updated_at: i64,
}
/// Escape `%`, `_` and `\` for a `LIKE … ESCAPE '\'` pattern.
fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' | '_' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            other => out.push(other),
        }
    }
    out
}

/// Map a parse failure on a text column to a rusqlite conversion error so it
/// can be used inside row-mapping closures.
fn bad_text(idx: usize, s: &str, err: impl std::fmt::Display + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        idx,
        rusqlite::types::Type::Text,
        Box::new(std::io::Error::other(format!("{s}: {err}"))),
    )
}

fn session_from_row(r: &Row<'_>) -> rusqlite::Result<SessionRow> {
    let id_text: String = r.get(0)?;
    let id = SessionId(
        id_text
            .parse()
            .map_err(|e| bad_text(0, "invalid session id", e))?,
    );
    Ok(SessionRow {
        id,
        title: r.get(1)?,
        doc_key: r.get(2)?,
        app: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
        pinned: r.get::<_, i64>(6)? != 0,
        model_profile: r.get(7)?,
        archived: r.get::<_, i64>(8)? != 0,
    })
}

fn message_from_row(r: &Row<'_>) -> rusqlite::Result<MessageRow> {
    let id_text: String = r.get(0)?;
    let id: Uuid = id_text
        .parse()
        .map_err(|e| bad_text(0, "invalid message id", e))?;
    let session_text: String = r.get(1)?;
    let session = SessionId(
        session_text
            .parse()
            .map_err(|e| bad_text(1, "invalid session id", e))?,
    );
    let role_text: String = r.get(3)?;
    let role = Role::parse(&role_text).map_err(|e| bad_text(3, "invalid role", e))?;
    Ok(MessageRow {
        id,
        session_id: session,
        seq: r.get(2)?,
        role,
        content: r.get(4)?,
        meta_json: r.get(5)?,
        created_at: r.get(6)?,
    })
}

fn tool_call_from_row(r: &Row<'_>) -> rusqlite::Result<ToolCallRow> {
    let id_text: String = r.get(0)?;
    let id = StepId(id_text.parse().map_err(|e| bad_text(0, "invalid step id", e))?);
    let msg_text: String = r.get(1)?;
    let message_id: Uuid = msg_text
        .parse()
        .map_err(|e| bad_text(1, "invalid message id", e))?;
    Ok(ToolCallRow {
        id,
        message_id,
        tool: r.get(2)?,
        args_json: r.get(3)?,
        risk: r.get(4)?,
        status: r.get(5)?,
        result_json: r.get(6)?,
        undo_token: r.get(7)?,
        started_at: r.get(8)?,
        finished_at: r.get(9)?,
    })
}
