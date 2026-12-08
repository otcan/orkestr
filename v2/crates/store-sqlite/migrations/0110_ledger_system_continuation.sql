-- Task Ledger M2 (ORK-896, docs/v2/task-ledger-architecture.md 15.3): typed
-- waits and dependencies, and bounded system-originated continuations.
-- Additive only: new tables, no change to existing ones (0109 is unchanged).
-- Rollback: ROLLBACK_0110_DDL in src/ledger/rollback.rs drops exactly these
-- tables (DDL-only down-step), only while ROLLBACK_0110_CHECK is 0.

-- A typed condition a task waits on. `scheduled_time` is a timed check
-- (`task.wait`, satisfied by the system when its continuation is admitted);
-- `task_outcome` and `fact` are satisfied by an agent with evidence. Every
-- satisfaction names who (actor, run, the system continuation it served)
-- and why.
CREATE TABLE ledger_dependencies (
 id TEXT PRIMARY KEY CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT NOT NULL,
 dependency_key TEXT NOT NULL CHECK(length(dependency_key) BETWEEN 1 AND 128),
 kind TEXT NOT NULL CHECK(kind IN ('scheduled_time','task_outcome','fact')),
 description TEXT NOT NULL CHECK(length(CAST(description AS BLOB)) BETWEEN 1 AND 500),
 until_ms INTEGER CHECK(until_ms IS NULL OR until_ms>0),
 timezone TEXT CHECK(timezone IS NULL OR length(timezone) BETWEEN 1 AND 64),
 upstream_task_id TEXT,
 state TEXT NOT NULL CHECK(state IN ('waiting','satisfied','superseded','cancelled')),
 satisfied_by TEXT CHECK(satisfied_by IS NULL OR satisfied_by IN ('agent','system')),
 satisfied_run_id TEXT CHECK(satisfied_run_id IS NULL OR length(satisfied_run_id)=36),
 satisfied_system_id TEXT CHECK(satisfied_system_id IS NULL OR length(satisfied_system_id)=36),
 satisfied_version INTEGER,
 evidence TEXT CHECK(evidence IS NULL OR (json_valid(evidence) AND length(evidence)<=16384)),
 satisfied_reason TEXT CHECK(satisfied_reason IS NULL OR length(CAST(satisfied_reason AS BLOB)) BETWEEN 1 AND 500),
 satisfied_ms INTEGER,
 created_run_id TEXT CHECK(created_run_id IS NULL OR length(created_run_id)=36),
 created_ms INTEGER NOT NULL,
 updated_ms INTEGER NOT NULL,
 CHECK((kind='task_outcome')=(upstream_task_id IS NOT NULL)),
 CHECK((kind='scheduled_time')=(until_ms IS NOT NULL)),
 CHECK((until_ms IS NULL)=(timezone IS NULL)),
 CHECK(upstream_task_id IS NULL OR upstream_task_id<>task_id),
 CHECK((state='satisfied')=(satisfied_by IS NOT NULL AND satisfied_ms IS NOT NULL)),
 CHECK(state='satisfied' OR (satisfied_run_id IS NULL AND satisfied_system_id IS NULL
  AND satisfied_version IS NULL AND evidence IS NULL AND satisfied_reason IS NULL)),
 UNIQUE(owner_id,task_id,dependency_key),
 UNIQUE(id,owner_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(upstream_task_id,owner_id) REFERENCES ledger_tasks(id,owner_id)
);
CREATE INDEX ledger_dependencies_by_task ON ledger_dependencies(task_id,state);
CREATE INDEX ledger_dependencies_by_upstream ON ledger_dependencies(upstream_task_id)
 WHERE upstream_task_id IS NOT NULL;
-- At most one open timed wait per task: a newer task.wait supersedes it.
CREATE UNIQUE INDEX ledger_dependencies_one_wait ON ledger_dependencies(task_id)
 WHERE kind='scheduled_time' AND state='waiting';

-- A system-originated continuation: why (cause, dependency, parent, and the
-- hop: automatic continuations admitted in the conversation since the last
-- owner-authored input or owner answer), when (due), under which owner Stop cut, and whether the
-- timer supervisor admitted it. Once admitted, a `ledger_continuations` row
-- with the same id follows its input like any continuation; this table is
-- never a queue of its own (the execution-window queue stays the launcher).
CREATE TABLE ledger_system_continuations (
 id TEXT PRIMARY KEY CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT NOT NULL,
 task_epoch INTEGER NOT NULL CHECK(task_epoch>0),
 cause TEXT NOT NULL CHECK(cause IN ('wait_elapsed','dependency_satisfied')),
 dependency_id TEXT NOT NULL,
 parent_id TEXT,
 hop INTEGER NOT NULL CHECK(hop BETWEEN 0 AND 5),
 stop_cut INTEGER NOT NULL CHECK(stop_cut>=0),
 due_ms INTEGER NOT NULL CHECK(due_ms>0),
 state TEXT NOT NULL CHECK(state IN ('scheduled','admitted','superseded','cancelled')),
 deferral TEXT CHECK(deferral IS NULL OR deferral IN ('paused','not_enrolled','conversation_unavailable','timers_paused','hourly_limit','daily_limit','queue_full','needs_direction','carried','disabled')),
 retry_ms INTEGER,
 closed TEXT CHECK(closed IS NULL OR closed IN ('owner_stop','task_closed','replaced')),
 message_id TEXT CHECK(message_id IS NULL OR length(message_id)=36),
 admitted_ms INTEGER,
 created_by TEXT NOT NULL CHECK(created_by IN ('agent','system')),
 created_run_id TEXT CHECK(created_run_id IS NULL OR length(created_run_id)=36),
 created_ms INTEGER NOT NULL,
 updated_ms INTEGER NOT NULL,
 CHECK((state='admitted')=(message_id IS NOT NULL AND admitted_ms IS NOT NULL)),
 CHECK(state='scheduled' OR (deferral IS NULL AND retry_ms IS NULL)),
 CHECK((state IN ('superseded','cancelled'))=(closed IS NOT NULL)),
 UNIQUE(owner_id,task_id,task_epoch),
 UNIQUE(id,owner_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(dependency_id,owner_id) REFERENCES ledger_dependencies(id,owner_id),
 FOREIGN KEY(parent_id,owner_id) REFERENCES ledger_system_continuations(id,owner_id)
);
-- At most one scheduled (not yet admitted) system continuation per task and
-- cause: a newer wait replaces the older wait's, and a satisfied dependency
-- never silently replaces a wait (nor the other way round).
CREATE UNIQUE INDEX ledger_system_one_scheduled ON ledger_system_continuations(task_id,cause)
 WHERE state='scheduled';
CREATE INDEX ledger_system_due ON ledger_system_continuations(owner_id,state,due_ms);
CREATE INDEX ledger_system_admitted ON ledger_system_continuations(owner_id,conversation_id,admitted_ms)
 WHERE admitted_ms IS NOT NULL;
CREATE INDEX ledger_system_by_message ON ledger_system_continuations(message_id)
 WHERE message_id IS NOT NULL;
CREATE INDEX ledger_system_by_run ON ledger_system_continuations(created_run_id)
 WHERE created_run_id IS NOT NULL;

-- The owner's per-conversation override of the system continuation limits
-- (owner decision 8 December 2026: defaults 6 per hour, 24 per day, owner
-- direction after 3 consecutive hops; overrides only by the owner). Written
-- only with the owner's browser session; 0 disables system continuations in
-- the conversation. Without a row the defaults apply.
CREATE TABLE ledger_system_limits (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 per_hour INTEGER NOT NULL CHECK(per_hour BETWEEN 0 AND 12),
 per_day INTEGER NOT NULL CHECK(per_day BETWEEN 0 AND 48),
 max_hops INTEGER NOT NULL CHECK(max_hops BETWEEN 0 AND 5),
 updated_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,conversation_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
