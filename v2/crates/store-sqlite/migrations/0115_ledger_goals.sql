-- Opt-in is independent of task enrollment. Unenrolling removes the opt-in.
CREATE TABLE ledger_goal_settings (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 PRIMARY KEY(owner_id,conversation_id),
 FOREIGN KEY(owner_id,conversation_id) REFERENCES ledger_enrollments(owner_id,conversation_id) ON DELETE CASCADE
);

CREATE TABLE ledger_goals (
 id TEXT PRIMARY KEY NOT NULL CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 state TEXT NOT NULL CHECK(json_valid(state) AND json_type(state)='object'),
 source_failure TEXT CHECK(source_failure IS NULL OR json_valid(source_failure)),
 revision INTEGER NOT NULL CHECK(revision>0),
 last_actor TEXT NOT NULL CHECK(last_actor IN ('agent','owner')),
 last_agent_run_id TEXT CHECK(last_agent_run_id IS NULL OR length(last_agent_run_id)=36),
 CHECK((last_actor='agent')=(last_agent_run_id IS NOT NULL)),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
CREATE INDEX ledger_goals_by_conversation ON ledger_goals(owner_id,conversation_id,id);

-- Each proposal owns one ordinary choice request. Revisions of the objective
-- produce distinct requests, so a response can never approve a different text.
CREATE TABLE ledger_goal_proposals (
 request_id TEXT PRIMARY KEY NOT NULL REFERENCES ledger_requests(id),
 goal_id TEXT NOT NULL REFERENCES ledger_goals(id),
 objective TEXT NOT NULL,
 recommendation TEXT NOT NULL
);
CREATE INDEX ledger_goal_proposals_by_goal ON ledger_goal_proposals(goal_id);

-- Keep a separate event sequence because ledger_events has a closed entity
-- CHECK. Task Center includes both sequences in its existing snapshot watch.
CREATE TABLE ledger_goal_events (
 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 goal_id TEXT REFERENCES ledger_goals(id),
 goal_revision INTEGER NOT NULL,
 event TEXT NOT NULL,
 command_id TEXT,
 actor TEXT NOT NULL CHECK(actor IN ('agent','owner')),
 agent_run_id TEXT CHECK(agent_run_id IS NULL OR length(agent_run_id)=36),
 occurred_ms INTEGER NOT NULL,
 source_key TEXT,
 source_fact TEXT CHECK(source_fact IS NULL OR json_valid(source_fact)),
 CHECK((actor='agent')=(agent_run_id IS NOT NULL)),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
CREATE INDEX ledger_goal_events_by_owner ON ledger_goal_events(owner_id,sequence);
CREATE UNIQUE INDEX ledger_goal_events_by_source ON ledger_goal_events(goal_id,source_key)
 WHERE source_key IS NOT NULL;
CREATE TRIGGER ledger_goal_events_fixed BEFORE UPDATE ON ledger_goal_events
BEGIN SELECT RAISE(ABORT,'goal events are append-only'); END;
CREATE TRIGGER ledger_goal_events_kept BEFORE DELETE ON ledger_goal_events
BEGIN SELECT RAISE(ABORT,'goal events are kept'); END;
