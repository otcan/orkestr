-- Polls for automatic acceptance should only visit undecided proposals.
CREATE INDEX production_runs_pending_acceptance
 ON production_runs(owner_id,conversation_id) WHERE state='awaiting_acceptance';
CREATE INDEX execution_window_inputs_window_message
 ON execution_window_inputs(window_id,message_id);

-- Ordered claims and status can skip consumed and retired input history.
CREATE INDEX reasoning_inbox_active_sequence
 ON reasoning_inbox(conversation_id,sequence) WHERE state IN ('queued','claimed');

-- A correlated event lookup on the UNION view can materialize all holds.
-- Make the branches disjoint so UNION ALL preserves one row per held event
-- and lets SQLite push the event key into each indexed branch.
DROP VIEW ordinary_input_holds;
CREATE VIEW ordinary_input_holds AS
 -- This rowid table's TEXT PRIMARY KEY permits NULL. Keep one if present,
 -- as the original UNION did, even though hold lookups use non-NULL keys.
 SELECT h.event_id FROM production_held_inputs h
 WHERE h.event_id IS NOT NULL OR h.rowid=(
   SELECT min(z.rowid) FROM production_held_inputs z WHERE z.event_id IS NULL)
 UNION ALL
 SELECT r.event_id FROM owner_input_retirements r
 WHERE NOT EXISTS(SELECT 1 FROM production_held_inputs h WHERE h.event_id=r.event_id)
 UNION ALL
 SELECT i.event_id FROM dormant_timer_inputs i
 JOIN dormant_timer_claims c ON c.claim_id=i.claim_id
 JOIN dormant_timers t ON t.owner_id=i.owner_id AND t.namespace=i.namespace
 WHERE (c.cancelled=1 OR c.generation!=i.generation OR t.generation!=i.generation
        OR t.state NOT IN ('enabled','exhausted'))
 AND NOT EXISTS(SELECT 1 FROM production_held_inputs h WHERE h.event_id=i.event_id)
 AND NOT EXISTS(SELECT 1 FROM owner_input_retirements r WHERE r.event_id=i.event_id);
