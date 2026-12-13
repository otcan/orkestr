CREATE TABLE ledger_goal_iteration_settings (
 goal_id TEXT PRIMARY KEY REFERENCES ledger_goals(id),
 task_id TEXT NOT NULL REFERENCES ledger_tasks(id),
 max_dispatches INTEGER NOT NULL CHECK(max_dispatches BETWEEN 0 AND 100),
 dispatches INTEGER NOT NULL DEFAULT 0 CHECK(dispatches >= 0),
 revision INTEGER NOT NULL DEFAULT 1 CHECK(revision > 0)
);

CREATE TABLE ledger_goal_iterations (
 id TEXT PRIMARY KEY CHECK(length(id)=36),
 goal_id TEXT NOT NULL REFERENCES ledger_goal_iteration_settings(goal_id),
 settings_revision INTEGER NOT NULL,
 source_key TEXT NOT NULL,
 result TEXT NOT NULL,
 recorded_ms INTEGER NOT NULL,
 decision TEXT,
 recovery_id TEXT UNIQUE REFERENCES ledger_system_continuations(id),
 continuation_id TEXT UNIQUE REFERENCES ledger_system_continuations(id),
 UNIQUE(goal_id, source_key)
);

CREATE UNIQUE INDEX ledger_goal_iteration_one_pending
 ON ledger_goal_iterations(goal_id) WHERE decision IS NULL;
