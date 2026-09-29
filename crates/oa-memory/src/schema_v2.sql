-- Self-learning memory (after Hindsight): what the agent did, what it concluded, what it keeps.

-- One row per finished task: the agent's own experience.
CREATE TABLE IF NOT EXISTS memory_experiences (
    id              TEXT PRIMARY KEY,
    session_id      TEXT NOT NULL DEFAULT '',
    request         TEXT NOT NULL,
    outcome         TEXT NOT NULL,
    steps           INTEGER NOT NULL DEFAULT 0,
    tools           TEXT NOT NULL DEFAULT '[]',
    app             TEXT NOT NULL DEFAULT '',
    feedback        TEXT NOT NULL DEFAULT '',
    duration_ms     INTEGER NOT NULL DEFAULT 0,
    reflected       INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_experiences_reflected ON memory_experiences (reflected, created_at);
CREATE INDEX IF NOT EXISTS idx_memory_experiences_session ON memory_experiences (session_id, created_at);

-- Conclusions drawn from experiences, with the evidence for and against them.
CREATE TABLE IF NOT EXISTS memory_observations (
    id              TEXT PRIMARY KEY,
    scope           TEXT NOT NULL,
    statement       TEXT NOT NULL,
    evidence        TEXT NOT NULL DEFAULT '[]',
    proof           INTEGER NOT NULL DEFAULT 0,
    contradictions  INTEGER NOT NULL DEFAULT 0,
    confidence      REAL NOT NULL DEFAULT 0.5,
    status          TEXT NOT NULL DEFAULT 'candidate',
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_observations_scope ON memory_observations (scope, status);

-- The standing summaries read before every task, one per scope.
CREATE TABLE IF NOT EXISTS memory_models (
    scope           TEXT PRIMARY KEY,
    text            TEXT NOT NULL,
    sources         INTEGER NOT NULL DEFAULT 0,
    updated_at      INTEGER NOT NULL
);
