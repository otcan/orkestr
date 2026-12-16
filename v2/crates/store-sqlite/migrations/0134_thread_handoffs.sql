-- A handoff is a scoped thread ask plus an explicit receiver decision.
-- Existing asks, tasks, histories, grants and queues retain their identities.
CREATE TABLE thread_ask_handoffs (
 ask_id TEXT PRIMARY KEY NOT NULL REFERENCES thread_asks(id),
 owner_id TEXT NOT NULL,
 source_task_id TEXT NOT NULL,
 source_task_revision INTEGER NOT NULL CHECK(source_task_revision>0),
 desired_result TEXT NOT NULL CHECK(length(CAST(desired_result AS BLOB)) BETWEEN 1 AND 1000),
 evidence_ids TEXT NOT NULL CHECK(json_valid(evidence_ids) AND json_type(evidence_ids)='array'),
 source_stop_sequence INTEGER NOT NULL CHECK(source_stop_sequence>=0),
 target_stop_sequence INTEGER NOT NULL CHECK(target_stop_sequence>=0),
 revision INTEGER NOT NULL DEFAULT 1 CHECK(revision IN (1,2)),
 decision TEXT CHECK(decision IS NULL OR decision IN ('accepted','declined')),
 decision_key TEXT,
 decision_digest TEXT CHECK(decision_digest IS NULL OR length(decision_digest)=64),
 decision_run_id TEXT REFERENCES production_runs(id),
 receiver_task_id TEXT,
 receiver_task_revision INTEGER CHECK(receiver_task_revision IS NULL OR receiver_task_revision>0),
 reason TEXT CHECK(reason IS NULL OR length(CAST(reason AS BLOB)) BETWEEN 1 AND 500),
 decided_ms INTEGER,
 CHECK((decision IS NULL)=(revision=1)),
 CHECK((decision IS NULL)=(decision_key IS NULL)),
 CHECK((decision IS NULL)=(decision_digest IS NULL)),
 CHECK((decision IS NULL)=(decision_run_id IS NULL)),
 CHECK((decision IS NULL)=(decided_ms IS NULL)),
 CHECK((decision IS 'accepted')=(receiver_task_id IS NOT NULL)),
 CHECK((receiver_task_id IS NULL)=(receiver_task_revision IS NULL)),
 CHECK((decision IS 'declined')=(reason IS NOT NULL)),
 FOREIGN KEY(source_task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(receiver_task_id,owner_id) REFERENCES ledger_tasks(id,owner_id)
);
CREATE INDEX thread_ask_handoffs_source ON thread_ask_handoffs(owner_id,source_task_id);
CREATE INDEX thread_ask_handoffs_receiver ON thread_ask_handoffs(owner_id,receiver_task_id);
-- A refusal releases this exact task scope for a fresh proposal. Accepted or
-- unanswered proposals keep their scope; old receipts remain immutable.
CREATE UNIQUE INDEX thread_ask_handoffs_active_source
 ON thread_ask_handoffs(owner_id,source_task_id,source_task_revision)
 WHERE decision IS NOT 'declined';
CREATE TRIGGER thread_ask_handoffs_fixed BEFORE UPDATE ON thread_ask_handoffs
 WHEN NEW.ask_id<>OLD.ask_id OR NEW.owner_id<>OLD.owner_id
  OR NEW.source_task_id<>OLD.source_task_id OR NEW.source_task_revision<>OLD.source_task_revision
  OR NEW.desired_result<>OLD.desired_result OR NEW.evidence_ids<>OLD.evidence_ids
  OR NEW.source_stop_sequence<>OLD.source_stop_sequence OR NEW.target_stop_sequence<>OLD.target_stop_sequence
  OR OLD.decision IS NOT NULL
BEGIN SELECT RAISE(ABORT,'thread handoff decision is fixed'); END;
CREATE TRIGGER thread_ask_handoffs_no_delete BEFORE DELETE ON thread_ask_handoffs
BEGIN SELECT RAISE(ABORT,'retain thread handoff decision'); END;
