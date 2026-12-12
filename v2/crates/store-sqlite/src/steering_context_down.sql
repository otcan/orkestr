-- Run only after the checksum and zero oversized-row guards pass, in the same
-- BEGIN IMMEDIATE transaction. The old CHECK also refuses lossy copying.
CREATE TABLE production_steering_64k (
 id TEXT PRIMARY KEY, owner_id TEXT NOT NULL REFERENCES owners(id),
 conversation_id TEXT NOT NULL REFERENCES conversations(id), run_id TEXT NOT NULL REFERENCES production_runs(id),
 request_key TEXT NOT NULL, semantic_digest TEXT NOT NULL, browser_token_hash TEXT NOT NULL,
 message_id TEXT NOT NULL UNIQUE REFERENCES messages(id), event_id TEXT NOT NULL UNIQUE REFERENCES events(id),
 scope_sequence INTEGER NOT NULL CHECK(scope_sequence>0),
 disposition TEXT NOT NULL CHECK(disposition IN ('reserved','queued_unsupported','queued_ordered')),
 state TEXT NOT NULL CHECK(state IN ('queued','reserved','delivery_unknown','acknowledged','rejected')),
 grant_hash TEXT, delivery_hash TEXT, written_bytes INTEGER NOT NULL DEFAULT 0 CHECK(written_bytes BETWEEN 0 AND 65536),
 UNIQUE(owner_id,conversation_id,request_key),
 CHECK((state='reserved' AND grant_hash IS NOT NULL AND delivery_hash IS NULL)
 OR (state='queued' AND grant_hash IS NULL AND delivery_hash IS NULL)
 OR (state IN ('delivery_unknown','acknowledged','rejected') AND grant_hash IS NULL AND delivery_hash IS NOT NULL))
);
INSERT INTO production_steering_64k(rowid,id,owner_id,conversation_id,run_id,request_key,semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,disposition,state,grant_hash,delivery_hash,written_bytes)
 SELECT rowid,id,owner_id,conversation_id,run_id,request_key,semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,disposition,state,grant_hash,delivery_hash,written_bytes FROM production_steering;
DROP TABLE production_steering;
-- Recreate with the exact original SQL, including its unquoted table name.
-- Historical preflight identifies raw sqlite_schema SQL, not equivalent DDL.
CREATE TABLE production_steering (
 id TEXT PRIMARY KEY, owner_id TEXT NOT NULL REFERENCES owners(id),
 conversation_id TEXT NOT NULL REFERENCES conversations(id), run_id TEXT NOT NULL REFERENCES production_runs(id),
 request_key TEXT NOT NULL, semantic_digest TEXT NOT NULL, browser_token_hash TEXT NOT NULL,
 message_id TEXT NOT NULL UNIQUE REFERENCES messages(id), event_id TEXT NOT NULL UNIQUE REFERENCES events(id),
 scope_sequence INTEGER NOT NULL CHECK(scope_sequence>0),
 disposition TEXT NOT NULL CHECK(disposition IN ('reserved','queued_unsupported','queued_ordered')),
 state TEXT NOT NULL CHECK(state IN ('queued','reserved','delivery_unknown','acknowledged','rejected')),
 grant_hash TEXT, delivery_hash TEXT, written_bytes INTEGER NOT NULL DEFAULT 0 CHECK(written_bytes BETWEEN 0 AND 65536),
 UNIQUE(owner_id,conversation_id,request_key),
 CHECK((state='reserved' AND grant_hash IS NOT NULL AND delivery_hash IS NULL)
 OR (state='queued' AND grant_hash IS NULL AND delivery_hash IS NULL)
 OR (state IN ('delivery_unknown','acknowledged','rejected') AND grant_hash IS NULL AND delivery_hash IS NOT NULL))
);
INSERT INTO production_steering(rowid,id,owner_id,conversation_id,run_id,request_key,semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,disposition,state,grant_hash,delivery_hash,written_bytes)
 SELECT rowid,id,owner_id,conversation_id,run_id,request_key,semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,disposition,state,grant_hash,delivery_hash,written_bytes FROM production_steering_64k;
DROP TABLE production_steering_64k;
CREATE UNIQUE INDEX production_steering_one_pending ON production_steering(run_id)
 WHERE state IN ('reserved','delivery_unknown');
DELETE FROM _sqlx_migrations WHERE version=126;
