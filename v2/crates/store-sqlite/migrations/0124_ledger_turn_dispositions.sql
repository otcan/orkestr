-- Durable accountability for eligible primary Deep work turns. Runtime outcome
-- remains separate; no task is completed or continuation admitted by these rows.
CREATE TABLE ledger_turn_dispositions (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 run_id TEXT PRIMARY KEY NOT NULL REFERENCES production_runs(id),
 input_message_id TEXT NOT NULL REFERENCES messages(id),
 status TEXT NOT NULL CHECK(status IN ('pending','recorded','unreconciled','reconciled')),
 revision INTEGER NOT NULL CHECK(revision>0),
 record TEXT CHECK(record IS NULL OR (json_valid(record) AND json_type(record)='object' AND length(record)<=131072)),
 reason TEXT,
 mutation_count INTEGER NOT NULL DEFAULT 0,
 recorded_mutation_count INTEGER NOT NULL DEFAULT 0,
 observed_run_state TEXT,
 reconciled_by_run_id TEXT REFERENCES production_runs(id),
 created_ms INTEGER NOT NULL,
 updated_ms INTEGER NOT NULL,
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
CREATE INDEX ledger_turn_dispositions_by_thread ON ledger_turn_dispositions(owner_id,conversation_id,status,updated_ms);
CREATE TABLE ledger_turn_disposition_events (
 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 run_id TEXT NOT NULL REFERENCES ledger_turn_dispositions(run_id),
 revision INTEGER NOT NULL,
 event TEXT NOT NULL,
 occurred_ms INTEGER NOT NULL,
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
CREATE INDEX ledger_turn_disposition_events_by_owner ON ledger_turn_disposition_events(owner_id,sequence);
CREATE TRIGGER ledger_turn_disposition_events_fixed BEFORE UPDATE ON ledger_turn_disposition_events
BEGIN SELECT RAISE(ABORT,'turn disposition events are append-only'); END;
CREATE TRIGGER ledger_turn_disposition_events_kept BEFORE DELETE ON ledger_turn_disposition_events
BEGIN SELECT RAISE(ABORT,'turn disposition events are kept'); END;
CREATE TABLE ledger_turn_affected_tasks (
 run_id TEXT NOT NULL REFERENCES ledger_turn_dispositions(run_id),
 task_id TEXT NOT NULL REFERENCES ledger_tasks(id),
 PRIMARY KEY(run_id,task_id)
);
CREATE INDEX ledger_turn_affected_tasks_by_task ON ledger_turn_affected_tasks(task_id,run_id);
