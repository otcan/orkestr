-- Poll proposal evidence without visiting a run's progress history.
CREATE INDEX production_observations_pending_completion
 ON production_observations(run_id,event_id)
 WHERE kind='completed_proposal' AND receipt_state='awaiting_acceptance';

-- Check only the proposed parent's delegations during acceptance discovery.
CREATE INDEX worker_provider_delegations_parent_run
 ON worker_provider_delegations(parent_run_id);

-- The scheduler polls the due range even when all enabled timers are in the future.
CREATE INDEX dormant_timers_enabled_due
 ON dormant_timers(owner_id,next_due_ms,namespace) WHERE state='enabled';
