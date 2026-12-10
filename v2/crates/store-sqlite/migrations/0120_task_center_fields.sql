-- Optional Task Center metadata over existing tasks and goals. NULL/no row is
-- unknown. The canonical task and goal schemas stay intact.
CREATE UNIQUE INDEX ledger_goals_by_owner_id ON ledger_goals(owner_id,id);

CREATE TABLE ledger_work_fields (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT,
 goal_id TEXT,
 linked_goal_id TEXT,
 fields TEXT NOT NULL CHECK(json_valid(fields) AND json_type(fields)='object'),
 CHECK((task_id IS NULL) != (goal_id IS NULL)),
 CHECK(linked_goal_id IS NULL OR task_id IS NOT NULL),
 UNIQUE(owner_id,task_id),
 UNIQUE(owner_id,goal_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(owner_id,goal_id) REFERENCES ledger_goals(owner_id,id),
 FOREIGN KEY(owner_id,linked_goal_id) REFERENCES ledger_goals(owner_id,id)
);
CREATE INDEX ledger_work_fields_by_thread ON ledger_work_fields(owner_id,conversation_id);
CREATE INDEX ledger_work_fields_by_link ON ledger_work_fields(owner_id,linked_goal_id,task_id)
 WHERE linked_goal_id IS NOT NULL;

CREATE TABLE ledger_evidence_refs (
 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
 id TEXT NOT NULL UNIQUE CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT,
 goal_id TEXT,
 kind TEXT NOT NULL CHECK(kind IN ('message','run','pull_request','task','request','dependency','thread_ask','receipt')),
 source_id TEXT NOT NULL CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 128),
 source_ms INTEGER NOT NULL CHECK(source_ms>0),
 reason TEXT NOT NULL CHECK(length(CAST(reason AS BLOB)) BETWEEN 1 AND 500),
 receipt_sequence INTEGER REFERENCES ledger_events(sequence),
 goal_receipt_sequence INTEGER REFERENCES ledger_goal_events(sequence),
 recorded_by TEXT NOT NULL CHECK(recorded_by IN ('owner','agent','system')),
 recorded_ms INTEGER NOT NULL,
 command_id TEXT NOT NULL,
 CHECK(receipt_sequence IS NULL OR goal_receipt_sequence IS NULL),
 CHECK((receipt_sequence IS NULL AND goal_receipt_sequence IS NULL) OR recorded_by IN ('owner','system')),
 CHECK((task_id IS NULL) != (goal_id IS NULL)),
 UNIQUE(owner_id,id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(owner_id,goal_id) REFERENCES ledger_goals(owner_id,id)
);
CREATE INDEX ledger_evidence_by_thread ON ledger_evidence_refs(owner_id,conversation_id,sequence);
CREATE INDEX ledger_evidence_ask_source ON ledger_evidence_refs(owner_id,conversation_id,kind,source_id);
CREATE INDEX ledger_evidence_by_task ON ledger_evidence_refs(owner_id,task_id,sequence);
CREATE INDEX ledger_evidence_by_goal ON ledger_evidence_refs(owner_id,goal_id,sequence);
CREATE TRIGGER ledger_evidence_fixed BEFORE UPDATE ON ledger_evidence_refs
BEGIN SELECT RAISE(ABORT,'evidence is append-only'); END;
CREATE TRIGGER ledger_evidence_kept BEFORE DELETE ON ledger_evidence_refs
BEGIN SELECT RAISE(ABORT,'evidence is kept'); END;

CREATE TABLE ledger_progress_marks (
 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 subject_kind TEXT NOT NULL CHECK(subject_kind IN ('task','goal')),
 subject_id TEXT NOT NULL CHECK(length(subject_id)=36),
 evidence_id TEXT NOT NULL UNIQUE,
 kind TEXT NOT NULL CHECK(kind IN ('checkpoint','deliverable','blocker_resolution')),
 fingerprint TEXT NOT NULL CHECK(length(fingerprint)=64),
 verified INTEGER NOT NULL CHECK(verified IN (0,1)),
 occurred_ms INTEGER NOT NULL CHECK(occurred_ms>0),
 summary TEXT NOT NULL CHECK(length(CAST(summary AS BLOB)) BETWEEN 1 AND 500),
 UNIQUE(owner_id,subject_kind,subject_id,kind,fingerprint,verified),
 FOREIGN KEY(owner_id,evidence_id) REFERENCES ledger_evidence_refs(owner_id,id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
CREATE INDEX ledger_progress_by_thread ON ledger_progress_marks(owner_id,conversation_id,verified,occurred_ms,sequence);
CREATE INDEX ledger_progress_by_subject ON ledger_progress_marks(owner_id,subject_kind,subject_id,verified,occurred_ms,sequence);
CREATE TRIGGER ledger_progress_fixed BEFORE UPDATE ON ledger_progress_marks
BEGIN SELECT RAISE(ABORT,'progress marks are append-only'); END;
CREATE TRIGGER ledger_progress_kept BEFORE DELETE ON ledger_progress_marks
BEGIN SELECT RAISE(ABORT,'progress marks are kept'); END;
