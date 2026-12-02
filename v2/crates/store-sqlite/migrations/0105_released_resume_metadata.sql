-- After an accepted Deep turn, the window's own supervisor reserves the
-- continuation setup (`production_resume_metadata`, state `issued`) and
-- confirms it when the next turn starts. A window that reconciliation closes
-- first can never confirm it: the close revokes its credential. The
-- unconfirmed row then fenced every successor opening of the conversation for
-- good, because a successor continues only from fully confirmed setups.
--
-- A reservation that provably reached no native turn (its session is still
-- ready at exactly the reserved generation, no run and no native request at or
-- after it) is now released into this archive when its window closes; the
-- successor reserves its own. One that did reach a native turn stays and
-- keeps fencing, as before: that setup is uncertain.
--
-- `reconciliation_id` names the reconciliation that closed the window. It is
-- NULL only for reservations this migration releases once, below.
CREATE TABLE execution_window_released_resume_metadata (
 id TEXT PRIMARY KEY,
 window_id TEXT NOT NULL REFERENCES execution_windows(id),
 reconciliation_id TEXT REFERENCES execution_window_reconciliations(id),
 prior_run_id TEXT NOT NULL REFERENCES production_runs(id),
 terminal_event_id TEXT NOT NULL REFERENCES events(id),
 context_id TEXT NOT NULL,
 incarnation_id TEXT NOT NULL,
 session_id TEXT NOT NULL REFERENCES session_bindings(id),
 binding_generation INTEGER NOT NULL CHECK(binding_generation>0),
 released_at_ms INTEGER NOT NULL CHECK(released_at_ms>0)
);
CREATE INDEX execution_window_released_resume_metadata_reconciliation
 ON execution_window_released_resume_metadata(reconciliation_id);

-- settle: release reservations already left behind by a closed window. Only
-- a conversation whose windows are all closed qualifies, and only the
-- reservation of the incarnation that ran its latest closed window, with the
-- same no-native-turn proof as at close.
INSERT INTO execution_window_released_resume_metadata(id,window_id,reconciliation_id,
 prior_run_id,terminal_event_id,context_id,incarnation_id,session_id,binding_generation,
 released_at_ms)
 SELECT rm.id,w.id,NULL,rm.prior_run_id,rm.terminal_event_id,rm.context_id,rm.incarnation_id,
 rm.session_id,rm.binding_generation,CAST(strftime('%s','now') AS INTEGER)*1000
 FROM production_resume_metadata rm
 JOIN execution_windows w ON w.context_id=rm.context_id AND w.incarnation_id=rm.incarnation_id
 AND w.state='closed' AND w.terminal_run_id=rm.prior_run_id
 AND w.generation=(SELECT max(latest.generation) FROM execution_windows latest
  WHERE latest.owner_id=w.owner_id AND latest.conversation_id=w.conversation_id)
 JOIN production_supervisors s ON s.context_id=rm.context_id AND s.incarnation_id=rm.incarnation_id
 AND s.lease_deadline_ms=0
 WHERE rm.state='issued' AND rm.confirmation_digest IS NULL
 AND NOT EXISTS(SELECT 1 FROM execution_windows live WHERE live.owner_id=w.owner_id
  AND live.conversation_id=w.conversation_id AND live.state!='closed')
 AND EXISTS(SELECT 1 FROM session_bindings b WHERE b.id=rm.session_id
  AND b.generation=rm.binding_generation AND b.state='ready')
 AND NOT EXISTS(SELECT 1 FROM production_runs r WHERE r.session_id=rm.session_id
  AND r.binding_generation>=rm.binding_generation)
 AND NOT EXISTS(SELECT 1 FROM production_requested_native n WHERE n.session_id=rm.session_id
  AND n.binding_generation>=rm.binding_generation);
DELETE FROM production_resume_metadata WHERE state='issued'
 AND id IN (SELECT id FROM execution_window_released_resume_metadata WHERE reconciliation_id IS NULL);
