-- Persist the exact receiving turn for batch-sent annotations so backlinks survive reloads.
ALTER TABLE diff_annotations ADD COLUMN sent_turn_id TEXT;
