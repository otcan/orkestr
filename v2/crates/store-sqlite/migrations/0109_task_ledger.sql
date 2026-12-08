-- Task Ledger (docs/v2/task-ledger-architecture.md, ORK-885). Additive only:
-- new tables, no change to existing ones. Rollback: ROLLBACK_0109_DDL in
-- src/ledger/mod.rs drops exactly these tables (DDL-only down-step).
--
-- Task lifecycle, task control, request state, request delivery, run links
-- and continuations are separate columns/tables. Every row is owner-scoped
-- and references its conversation through (conversation_id, owner_id).

-- Conversations whose agent may write ledger state (pilot enrollment).
CREATE TABLE ledger_enrollments (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 enrolled_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,conversation_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);

CREATE TABLE ledger_tasks (
 id TEXT PRIMARY KEY CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 number INTEGER NOT NULL CHECK(number>0),
 task_key TEXT NOT NULL CHECK(length(task_key) BETWEEN 1 AND 128),
 title TEXT NOT NULL CHECK(length(CAST(title AS BLOB)) BETWEEN 1 AND 200),
 outcome TEXT NOT NULL CHECK(length(CAST(outcome AS BLOB)) BETWEEN 1 AND 4000),
 acceptance TEXT NOT NULL CHECK(length(CAST(acceptance AS BLOB)) BETWEEN 1 AND 4000),
 lifecycle TEXT NOT NULL CHECK(lifecycle IN ('planned','active','completed','cancelled')),
 control TEXT NOT NULL CHECK(control IN ('enabled','paused')),
 paused_until_ms INTEGER,
 paused_by TEXT CHECK(paused_by IS NULL OR paused_by IN ('owner','agent','system')),
 priority INTEGER NOT NULL CHECK(priority BETWEEN 0 AND 3),
 deadline_ms INTEGER,
 deadline_timezone TEXT CHECK(deadline_timezone IS NULL OR length(deadline_timezone) BETWEEN 1 AND 64),
 parent_task_id TEXT REFERENCES ledger_tasks(id),
 checkpoint TEXT CHECK(checkpoint IS NULL OR length(CAST(checkpoint AS BLOB)) BETWEEN 1 AND 8000),
 next_step TEXT CHECK(next_step IS NULL OR length(CAST(next_step AS BLOB)) BETWEEN 1 AND 500),
 completion TEXT CHECK(completion IS NULL OR json_valid(completion)),
 -- Bumped each time the task becomes eligible to continue; continuation
 -- dedupe keys use it, so several satisfied blockers give one continuation.
 eligibility_epoch INTEGER NOT NULL DEFAULT 0 CHECK(eligibility_epoch>=0),
 revision INTEGER NOT NULL CHECK(revision>0),
 created_by TEXT NOT NULL CHECK(created_by IN ('owner','agent','system')),
 created_ms INTEGER NOT NULL,
 updated_ms INTEGER NOT NULL,
 CHECK((control='paused')=(paused_by IS NOT NULL)),
 CHECK((lifecycle='completed')=(completion IS NOT NULL)),
 UNIQUE(owner_id,number),
 UNIQUE(owner_id,conversation_id,task_key),
 UNIQUE(id,owner_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
CREATE INDEX ledger_tasks_by_conversation ON ledger_tasks(owner_id,conversation_id,lifecycle);
CREATE INDEX ledger_tasks_by_lifecycle ON ledger_tasks(owner_id,lifecycle,updated_ms);

CREATE TABLE ledger_requests (
 id TEXT PRIMARY KEY CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT,
 number INTEGER NOT NULL CHECK(number>0),
 request_key TEXT NOT NULL CHECK(length(request_key) BETWEEN 1 AND 128),
 kind TEXT NOT NULL CHECK(kind IN ('information','choice','approval','review','access','direction')),
 addressee TEXT NOT NULL DEFAULT 'owner' CHECK(addressee IN ('owner')),
 question TEXT NOT NULL CHECK(length(CAST(question AS BLOB)) BETWEEN 1 AND 4000),
 context TEXT CHECK(context IS NULL OR length(CAST(context AS BLOB)) BETWEEN 1 AND 4000),
 options TEXT CHECK(options IS NULL OR json_valid(options)),
 recommended TEXT CHECK(recommended IS NULL OR length(CAST(recommended AS BLOB)) BETWEEN 1 AND 500),
 after_answer TEXT NOT NULL CHECK(length(CAST(after_answer AS BLOB)) BETWEEN 1 AND 500),
 blocking INTEGER NOT NULL CHECK(blocking IN (0,1)),
 action_digest TEXT CHECK(action_digest IS NULL OR length(action_digest)=64),
 action_summary TEXT CHECK(action_summary IS NULL OR length(CAST(action_summary AS BLOB)) BETWEEN 1 AND 4000),
 state TEXT NOT NULL CHECK(state IN ('open','response_received','satisfied','declined','cancelled','superseded','expired')),
 revision INTEGER NOT NULL CHECK(revision>0),
 delivery TEXT NOT NULL CHECK(delivery IN ('in_reply','web_only','sent','failed','uncertain')),
 opened_run_id TEXT,
 answer_response_id TEXT,
 expires_ms INTEGER,
 created_ms INTEGER NOT NULL,
 updated_ms INTEGER NOT NULL,
 CHECK((kind='approval')=(action_digest IS NOT NULL)),
 CHECK((action_digest IS NULL)=(action_summary IS NULL)),
 UNIQUE(owner_id,number),
 UNIQUE(owner_id,conversation_id,request_key),
 UNIQUE(id,owner_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id)
);
CREATE INDEX ledger_requests_open ON ledger_requests(owner_id,state,created_ms);
CREATE INDEX ledger_requests_by_task ON ledger_requests(task_id,state);
CREATE INDEX ledger_requests_by_conversation ON ledger_requests(owner_id,conversation_id,state);

-- Every submitted answer is kept, including duplicates, conflicts and stale
-- ones; only `accepted` ones change a request.
CREATE TABLE ledger_responses (
 id TEXT PRIMARY KEY CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 request_id TEXT NOT NULL,
 request_revision INTEGER NOT NULL CHECK(request_revision>0),
 actor TEXT NOT NULL CHECK(actor IN ('owner','agent','system')),
 channel TEXT NOT NULL CHECK(channel IN ('web','whatsapp','agent','system')),
 source_message_id TEXT,
 binding TEXT CHECK(binding IS NULL OR binding IN ('reply_quote','explicit_ref','agent_proposed','ambiguous','none')),
 value TEXT NOT NULL CHECK(json_valid(value) AND length(value)<=8192),
 validation TEXT NOT NULL CHECK(validation IN ('accepted','duplicate','conflict','stale','pending','rejected')),
 note TEXT CHECK(note IS NULL OR length(note)<=200),
 command_id TEXT NOT NULL,
 created_ms INTEGER NOT NULL,
 UNIQUE(id,owner_id),
 FOREIGN KEY(request_id,owner_id) REFERENCES ledger_requests(id,owner_id)
);
CREATE INDEX ledger_responses_by_request ON ledger_responses(request_id,created_ms);
CREATE INDEX ledger_responses_by_message ON ledger_responses(owner_id,source_message_id);
CREATE TRIGGER ledger_responses_fixed BEFORE UPDATE ON ledger_responses
BEGIN SELECT RAISE(ABORT,'ledger response is immutable'); END;
CREATE TRIGGER ledger_responses_kept BEFORE DELETE ON ledger_responses
BEGIN SELECT RAISE(ABORT,'ledger response is kept'); END;

-- Links between tasks and existing runtime runs (production_runs ids).
CREATE TABLE ledger_task_runs (
 task_id TEXT NOT NULL,
 owner_id TEXT NOT NULL,
 run_id TEXT NOT NULL CHECK(length(run_id)=36),
 linked_ms INTEGER NOT NULL,
 PRIMARY KEY(task_id,run_id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id)
);
CREATE INDEX ledger_task_runs_by_run ON ledger_task_runs(run_id);

-- Correlation and deduplication of follow-up work, never an executable
-- queue: the existing execution-window queue stays the only launcher.
CREATE TABLE ledger_continuations (
 id TEXT PRIMARY KEY CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT,
 request_id TEXT,
 response_id TEXT,
 purpose TEXT NOT NULL CHECK(purpose IN ('continue_task_step','validate_response','replan_thread')),
 dedupe_key TEXT NOT NULL CHECK(length(dedupe_key) BETWEEN 1 AND 200),
 state TEXT NOT NULL CHECK(state IN ('pending','queued','carried','held','started','finished','cancelled')),
 hold TEXT CHECK(hold IS NULL OR hold IN ('paused','source_superseded','no_source_run','conversation_unavailable','needs_owner_session','queue_full')),
 message_id TEXT,
 run_id TEXT,
 created_ms INTEGER NOT NULL,
 updated_ms INTEGER NOT NULL,
 CHECK((state='held')=(hold IS NOT NULL)),
 UNIQUE(owner_id,dedupe_key),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id)
);
CREATE INDEX ledger_continuations_open ON ledger_continuations(owner_id,state,updated_ms);
CREATE INDEX ledger_continuations_by_task ON ledger_continuations(task_id,state);
CREATE INDEX ledger_continuations_by_message ON ledger_continuations(message_id);

-- Append-only history with a monotonic sequence.
CREATE TABLE ledger_events (
 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 entity TEXT NOT NULL CHECK(entity IN ('task','request','response','continuation')),
 entity_id TEXT NOT NULL CHECK(length(entity_id)=36),
 entity_revision INTEGER NOT NULL CHECK(entity_revision>=0),
 event TEXT NOT NULL CHECK(length(event) BETWEEN 1 AND 64),
 actor TEXT NOT NULL CHECK(actor IN ('owner','agent','system')),
 channel TEXT NOT NULL CHECK(channel IN ('web','whatsapp','agent','system')),
 command_id TEXT,
 occurred_ms INTEGER NOT NULL
);
CREATE INDEX ledger_events_by_owner ON ledger_events(owner_id,sequence);
CREATE INDEX ledger_events_by_entity ON ledger_events(entity_id,sequence);
CREATE TRIGGER ledger_events_append_only BEFORE UPDATE ON ledger_events
BEGIN SELECT RAISE(ABORT,'ledger events are append-only'); END;
CREATE TRIGGER ledger_events_kept BEFORE DELETE ON ledger_events
BEGIN SELECT RAISE(ABORT,'ledger events are kept'); END;

-- Durable command results for replay: same scope + command id + digest
-- returns the stored receipt; another digest is a conflict.
CREATE TABLE ledger_command_receipts (
 owner_id TEXT NOT NULL,
 scope TEXT NOT NULL CHECK(length(scope) BETWEEN 1 AND 80),
 command_id TEXT NOT NULL CHECK(length(command_id) BETWEEN 1 AND 160),
 kind TEXT NOT NULL CHECK(length(kind) BETWEEN 1 AND 32),
 digest TEXT NOT NULL CHECK(length(digest)=64),
 receipt TEXT NOT NULL CHECK(json_valid(receipt)),
 created_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,scope,command_id)
);
CREATE TRIGGER ledger_command_receipts_fixed BEFORE UPDATE ON ledger_command_receipts
BEGIN SELECT RAISE(ABORT,'ledger command receipt is immutable'); END;

-- Owner messages considered for request binding (WhatsApp/web replies), so
-- a restart or a repeated delivery never binds a message twice.
CREATE TABLE ledger_message_links (
 owner_id TEXT NOT NULL,
 message_id TEXT NOT NULL CHECK(length(message_id)=36),
 conversation_id TEXT NOT NULL,
 binding TEXT NOT NULL CHECK(binding IN ('reply_quote','explicit_ref','agent_proposed','ambiguous','none')),
 request_id TEXT,
 response_id TEXT,
 considered_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,message_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);

-- Reply binding progress per conversation: the highest message sequence the
-- binder has read. It reads messages in sequence order through
-- UNIQUE(conversation_id,sequence); link rows written by other paths never
-- move it.
CREATE TABLE ledger_binding_cursors (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 sequence INTEGER NOT NULL CHECK(sequence>=0),
 updated_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,conversation_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
