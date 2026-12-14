-- A validated native work-context envelope can exceed the old 64 KiB offset.
-- The 98,304-byte frame is followed by one newline counted in transport offsets.
-- Preserve every steering row and rowid; widen only the written byte bound.
CREATE TABLE production_steering_96k (
 id TEXT PRIMARY KEY, owner_id TEXT NOT NULL REFERENCES owners(id),
 conversation_id TEXT NOT NULL REFERENCES conversations(id), run_id TEXT NOT NULL REFERENCES production_runs(id),
 request_key TEXT NOT NULL, semantic_digest TEXT NOT NULL, browser_token_hash TEXT NOT NULL,
 message_id TEXT NOT NULL UNIQUE REFERENCES messages(id), event_id TEXT NOT NULL UNIQUE REFERENCES events(id),
 scope_sequence INTEGER NOT NULL CHECK(scope_sequence>0),
 disposition TEXT NOT NULL CHECK(disposition IN ('reserved','queued_unsupported','queued_ordered')),
 state TEXT NOT NULL CHECK(state IN ('queued','reserved','delivery_unknown','acknowledged','rejected')),
 grant_hash TEXT, delivery_hash TEXT, written_bytes INTEGER NOT NULL DEFAULT 0 CHECK(written_bytes BETWEEN 0 AND 98305),
 UNIQUE(owner_id,conversation_id,request_key),
 CHECK((state='reserved' AND grant_hash IS NOT NULL AND delivery_hash IS NULL)
 OR (state='queued' AND grant_hash IS NULL AND delivery_hash IS NULL)
 OR (state IN ('delivery_unknown','acknowledged','rejected') AND grant_hash IS NULL AND delivery_hash IS NOT NULL))
);
INSERT INTO production_steering_96k(rowid,id,owner_id,conversation_id,run_id,request_key,semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,disposition,state,grant_hash,delivery_hash,written_bytes)
 SELECT rowid,id,owner_id,conversation_id,run_id,request_key,semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,disposition,state,grant_hash,delivery_hash,written_bytes FROM production_steering;
DROP TABLE production_steering;
ALTER TABLE production_steering_96k RENAME TO production_steering;
CREATE UNIQUE INDEX production_steering_one_pending ON production_steering(run_id)
 WHERE state IN ('reserved','delivery_unknown');
