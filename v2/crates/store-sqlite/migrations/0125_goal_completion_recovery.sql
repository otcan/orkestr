-- A bounded, durable scan cursor over canonical task-completion events.
-- No goal, task, permission or continuation is created by this migration.
CREATE TABLE ledger_goal_recovery_cursors (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 last_sequence INTEGER NOT NULL CHECK(last_sequence>=0),
 updated_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,conversation_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);

-- Capture the authoritative runtime Stop watermark in the same transaction
-- as task completion. Wall-clock timestamps cannot establish this ordering.
CREATE TABLE ledger_goal_completion_fences (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT NOT NULL,
 task_revision INTEGER NOT NULL CHECK(task_revision>0),
 stop_cut INTEGER NOT NULL CHECK(stop_cut>=0),
 PRIMARY KEY(owner_id,task_id,task_revision),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
