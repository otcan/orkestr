-- Optional standing policy. The existing supervisor remains the only launcher.
CREATE TABLE ledger_continuous_goals (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 goal_id TEXT NOT NULL,
 task_id TEXT NOT NULL,
 revision INTEGER NOT NULL CHECK(revision>0),
 max_wakes INTEGER NOT NULL CHECK(max_wakes BETWEEN 0 AND 24),
 updated_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,goal_id),
 FOREIGN KEY(owner_id,goal_id) REFERENCES ledger_goals(owner_id,id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);

CREATE TABLE ledger_goal_iterations (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 goal_id TEXT NOT NULL,
 evidence_id TEXT NOT NULL,
 task_id TEXT NOT NULL,
 policy_revision INTEGER NOT NULL,
 goal_revision INTEGER NOT NULL,
 task_revision INTEGER NOT NULL,
 result_run_id TEXT NOT NULL,
 result_input_id TEXT NOT NULL,
 stop_cut INTEGER NOT NULL,
 outcome TEXT NOT NULL CHECK(json_valid(outcome)),
 recorded_ms INTEGER NOT NULL,
 decision TEXT CHECK(decision IS NULL OR json_valid(decision)),
 decision_run_id TEXT,
 planning_id TEXT UNIQUE,
 execution_id TEXT UNIQUE,
 recovery_hold TEXT,
 PRIMARY KEY(owner_id,goal_id,evidence_id),
 UNIQUE(owner_id,goal_id,result_run_id),
 FOREIGN KEY(owner_id,goal_id) REFERENCES ledger_continuous_goals(owner_id,goal_id),
 FOREIGN KEY(owner_id,evidence_id) REFERENCES ledger_evidence_refs(owner_id,id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(planning_id,owner_id) REFERENCES ledger_system_continuations(id,owner_id),
 FOREIGN KEY(execution_id,owner_id) REFERENCES ledger_system_continuations(id,owner_id)
);
CREATE UNIQUE INDEX ledger_goal_iteration_one_decision ON ledger_goal_iterations(owner_id,goal_id)
 WHERE decision IS NULL AND recovery_hold IS NULL;
CREATE INDEX ledger_goal_iteration_recovery ON ledger_goal_iterations(owner_id,recorded_ms)
 WHERE decision IS NULL AND planning_id IS NULL AND recovery_hold IS NULL;
