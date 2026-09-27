CREATE TABLE IF NOT EXISTS memory_items (
    id              TEXT PRIMARY KEY,
    kind            TEXT NOT NULL,
    content         TEXT NOT NULL,
    topic           TEXT NOT NULL DEFAULT '',
    normalized_key  TEXT NOT NULL DEFAULT '',
    importance      INTEGER NOT NULL DEFAULT 3,
    origin          TEXT NOT NULL DEFAULT 'extracted',
    status          TEXT NOT NULL DEFAULT 'active',
    source_session  TEXT NOT NULL DEFAULT '',
    source_message  TEXT NOT NULL DEFAULT '',
    valid_from      INTEGER NOT NULL,
    invalid_at      INTEGER,
    expires_at      INTEGER,
    replaces_id     TEXT NOT NULL DEFAULT '',
    superseded_by   TEXT NOT NULL DEFAULT '',
    last_used_at    INTEGER,
    use_count       INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_items_status_kind ON memory_items (status, kind);
CREATE INDEX IF NOT EXISTS idx_memory_items_key ON memory_items (normalized_key);
CREATE INDEX IF NOT EXISTS idx_memory_items_replaces ON memory_items (replaces_id);

CREATE TABLE IF NOT EXISTS memory_tombstones (
    id              TEXT PRIMARY KEY,
    topic           TEXT NOT NULL DEFAULT '',
    fingerprint     TEXT NOT NULL UNIQUE,
    source_message  TEXT NOT NULL DEFAULT '',
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_tombstones_message ON memory_tombstones (source_message);

CREATE TABLE IF NOT EXISTS memory_topics (
    id              TEXT PRIMARY KEY,
    normalized_key  TEXT NOT NULL UNIQUE,
    topic           TEXT NOT NULL DEFAULT '',
    aliases         TEXT NOT NULL DEFAULT '[]',
    hits            INTEGER NOT NULL DEFAULT 0,
    last_seen_at    INTEGER NOT NULL,
    promoted_at     INTEGER,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS memory_embeddings (
    item_id         TEXT PRIMARY KEY,
    model           TEXT NOT NULL,
    dims            INTEGER NOT NULL,
    vector          BLOB NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS memory_sessions (
    session_id      TEXT PRIMARY KEY,
    cursor_at       INTEGER,
    cursor_id       TEXT NOT NULL DEFAULT '',
    pending         INTEGER NOT NULL DEFAULT 0,
    failures        INTEGER NOT NULL DEFAULT 0,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS memory_meta (
    key             TEXT PRIMARY KEY,
    value           INTEGER NOT NULL
);
