-- Skills drafted from what was learned (`/refine`); used only after the user accepts one.
CREATE TABLE IF NOT EXISTS memory_skill_proposals (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    description     TEXT NOT NULL,
    body            TEXT NOT NULL,
    rationale       TEXT NOT NULL DEFAULT '',
    sources         TEXT NOT NULL DEFAULT '[]',
    status          TEXT NOT NULL DEFAULT 'pending',
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_skill_proposals_status ON memory_skill_proposals (status, created_at);
