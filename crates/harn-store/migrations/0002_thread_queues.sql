-- Retain the revision even after the final item leaves, so stale edits cannot target new prompts.
CREATE TABLE IF NOT EXISTS thread_queues (
    thread_id   TEXT PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
    revision    INTEGER NOT NULL,
    paused      INTEGER NOT NULL CHECK (paused IN (0, 1)),
    items_json  TEXT NOT NULL
) STRICT;
