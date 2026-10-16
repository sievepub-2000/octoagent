//! Schema definition (§14.2) as rusqlite_migration migrations.
//!
//! Version 1 creates the whole schema. Later releases append `M::up` entries —
//! never edit an existing one.

use rusqlite_migration::{M, Migrations};

/// The full schema, matching design doc §14.2.
///
/// Notes:
/// - `messages_fts` is an external-content FTS5 table kept in sync by three
///   triggers, so the message text is stored only once.
/// - The trigram tokenizer makes substring search work for Chinese text.
const SCHEMA_V1: &str = r#"
CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    doc_key TEXT,
    app TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0,
    model_profile TEXT,
    archived INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE messages (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('user','assistant','tool','system')),
    content TEXT NOT NULL,
    meta_json TEXT,
    created_at INTEGER NOT NULL
);

CREATE TABLE tool_calls (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    tool TEXT NOT NULL,
    args_json TEXT NOT NULL,
    risk TEXT NOT NULL,
    status TEXT NOT NULL,
    result_json TEXT,
    undo_token TEXT,
    started_at INTEGER NOT NULL,
    finished_at INTEGER
);

CREATE TABLE snapshots (
    id TEXT PRIMARY KEY,
    tool_call_id TEXT NOT NULL REFERENCES tool_calls(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    doc_key TEXT NOT NULL,
    payload BLOB NOT NULL,
    bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);

CREATE TABLE approvals (
    id TEXT PRIMARY KEY,
    session_id TEXT,
    risk TEXT,
    scope TEXT,
    decision TEXT,
    created_at INTEGER
);

CREATE TABLE usage (
    id INTEGER PRIMARY KEY,
    profile TEXT,
    prompt_tokens INTEGER,
    completion_tokens INTEGER,
    ttft_ms INTEGER,
    total_ms INTEGER,
    created_at INTEGER
);

CREATE VIRTUAL TABLE messages_fts USING fts5(
    content,
    content='messages',
    content_rowid='rowid',
    tokenize='trigram'
);

CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, content) VALUES (new.rowid, new.content);
END;

CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
END;

CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
    INSERT INTO messages_fts(rowid, content) VALUES (new.rowid, new.content);
END;

CREATE INDEX idx_messages_session ON messages(session_id, seq);
CREATE INDEX idx_sessions_doc ON sessions(doc_key, updated_at DESC);
"#;

/// Version 2 (2026-10-01, D1): summaries of the older part of long conversations, made ahead
/// of time by the guard's upkeep worker so reopening one does not wait for the model.
const SCHEMA_V2: &str = r#"
CREATE TABLE session_summaries (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    cut INTEGER NOT NULL,
    messages INTEGER NOT NULL,
    summary TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

/// Version 3 (2026-10-17, S6): what stays pinned for a conversation however long it gets: its
/// goal and the approaches tried and abandoned (JSON written by `oa_agent::pinned`).
const SCHEMA_V3: &str = r#"
CREATE TABLE session_state (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    goal_json TEXT,
    abandoned_json TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER NOT NULL
);
"#;

/// All migrations, oldest first.
pub(crate) fn migrations() -> Migrations<'static> {
    Migrations::new(vec![M::up(SCHEMA_V1), M::up(SCHEMA_V2), M::up(SCHEMA_V3)])
}
