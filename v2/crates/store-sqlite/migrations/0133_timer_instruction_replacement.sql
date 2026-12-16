-- Keep the existing append-only instruction history, while allowing an
-- authenticated owner to edit a native timer that was not created by an agent.
-- No timer, grant, revision, instruction or pending occurrence is invented.
DROP TRIGGER agent_timer_instruction_updates_fixed;
DROP TRIGGER agent_timer_instruction_updates_no_delete;
CREATE TABLE timer_instruction_updates_copy (
 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL, namespace TEXT NOT NULL,
 generation INTEGER NOT NULL CHECK(generation>0),
 request_key TEXT NOT NULL CHECK(length(CAST(request_key AS BLOB)) BETWEEN 1 AND 128),
 instruction TEXT NOT NULL CHECK(length(CAST(instruction AS BLOB)) BETWEEN 1 AND 32768),
 instruction_digest TEXT NOT NULL CHECK(length(instruction_digest)=64),
 created_ms INTEGER NOT NULL,
 UNIQUE(owner_id,namespace,generation,request_key),
 FOREIGN KEY(owner_id,namespace) REFERENCES dormant_timers(owner_id,namespace),
 FOREIGN KEY(owner_id,namespace,generation) REFERENCES durable_timer_authorities(owner_id,namespace,generation)
);
INSERT INTO timer_instruction_updates_copy SELECT * FROM agent_timer_instruction_updates;
DROP TABLE agent_timer_instruction_updates;
ALTER TABLE timer_instruction_updates_copy RENAME TO agent_timer_instruction_updates;
CREATE TRIGGER agent_timer_instruction_updates_fixed BEFORE UPDATE ON agent_timer_instruction_updates
 BEGIN SELECT RAISE(ABORT,'immutable timer instruction update'); END;
CREATE TRIGGER agent_timer_instruction_updates_no_delete BEFORE DELETE ON agent_timer_instruction_updates
 BEGIN SELECT RAISE(ABORT,'retain timer instruction update'); END;

-- A retired input remains in history. Its cancelled claim is already fenced
-- by ordinary_input_holds at all ordinary admission seams.
CREATE TABLE timer_input_supersessions (
 claim_id TEXT PRIMARY KEY REFERENCES dormant_timer_claims(claim_id),
 timer_revision INTEGER NOT NULL CHECK(timer_revision>0),
 created_ms INTEGER NOT NULL
);
CREATE TRIGGER timer_input_supersessions_fixed BEFORE UPDATE ON timer_input_supersessions
 BEGIN SELECT RAISE(ABORT,'immutable timer supersession'); END;
CREATE TRIGGER timer_input_supersessions_no_delete BEFORE DELETE ON timer_input_supersessions
 BEGIN SELECT RAISE(ABORT,'retain timer supersession'); END;
