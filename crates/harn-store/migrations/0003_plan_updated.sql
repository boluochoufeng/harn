-- Rebuild the event kind constraint without changing replay cursors.
CREATE TABLE events_next (
    seq             INTEGER PRIMARY KEY,
    thread_id       TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    turn_id         TEXT,
    kind            TEXT NOT NULL CHECK (kind IN (
        'user_message', 'assistant_message', 'reasoning', 'plan_updated',
        'tool_call', 'tool_result', 'approval_requested', 'approval_resolved',
        'question_asked', 'question_answered', 'turn_started', 'turn_completed',
        'turn_cancelled', 'handoff_in', 'usage_reported', 'error'
    )),
    payload_json    TEXT NOT NULL,
    created_at_ms   INTEGER NOT NULL
) STRICT;
INSERT INTO events_next SELECT seq, thread_id, turn_id, kind, payload_json, created_at_ms FROM events;

-- DROP TABLE may apply ON DELETE SET NULL to checkpoint links.
CREATE TABLE checkpoint_links (id TEXT PRIMARY KEY, event_seq INTEGER NOT NULL) STRICT;
INSERT INTO checkpoint_links SELECT id, event_seq FROM checkpoints WHERE event_seq IS NOT NULL;
DROP TABLE events;
ALTER TABLE events_next RENAME TO events;
CREATE INDEX idx_events_thread_seq ON events(thread_id, seq);
UPDATE checkpoints SET event_seq = (SELECT event_seq FROM checkpoint_links WHERE checkpoint_links.id = checkpoints.id)
WHERE id IN (SELECT id FROM checkpoint_links);
DROP TABLE checkpoint_links;
