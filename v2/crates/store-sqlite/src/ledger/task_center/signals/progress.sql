, progress_clocks AS MATERIALIZED (
 SELECT r.*,
   max(r.linked_ms,
     coalesce((SELECT max(cast(round(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER))
        FROM production_observations o JOIN events e ON e.id=o.event_id
        WHERE o.run_id=r.run_id AND o.dispatch_fence=r.dispatch_fence AND o.kind='started'
          AND e.owner_id=?1 AND e.conversation_id=r.conversation_id),0),
     coalesce((SELECT min(l.lease_deadline_ms) FROM production_run_leases l
        WHERE l.run_id=r.run_id AND l.dispatch_fence=r.dispatch_fence AND l.purpose='execution'),?2),
     coalesce((SELECT max(p.occurred_ms) FROM ledger_progress_marks p
       WHERE p.owner_id=?1 AND p.subject_kind='task' AND p.subject_id=r.task_id
         AND p.verified=1 AND p.conversation_id=r.conversation_id),0)) AS since_ms,
   CASE WHEN r.state='starting' THEN ?8 WHEN r.provider_kind='claude' THEN ?10 ELSE ?9 END AS age_ms,
   (SELECT max(p.sequence) FROM ledger_progress_marks p WHERE p.owner_id=?1
       AND p.subject_kind='task' AND p.subject_id=r.task_id AND p.verified=1
       AND p.conversation_id=r.conversation_id) AS progress_mark
 FROM linked_runs r
 WHERE r.lifecycle IN ('active','planned') AND r.role='deep' AND r.state IN ('starting','running')
   AND r.lease_deadline_ms>?2 AND NOT EXISTS(SELECT 1 FROM production_acceptances a
      WHERE a.run_id=r.run_id AND a.owner_id=?1 AND a.conversation_id=r.conversation_id)
   AND NOT EXISTS(SELECT 1 FROM worker_provider_delegations d
     LEFT JOIN production_runs w ON w.id=d.admitted_run_id AND w.owner_id=d.owner_id
       AND w.conversation_id=d.conversation_id
     WHERE d.parent_run_id=r.run_id AND d.owner_id=?1 AND d.conversation_id=r.conversation_id
       AND ((d.state='delegated' AND d.expires_at_ms>?2)
         OR (d.state='admitted' AND w.state IN ('starting','running','awaiting_acceptance'))))
   AND NOT EXISTS(SELECT 1 FROM worker_tasks w INDEXED BY worker_tasks_parent_queue
     WHERE w.parent_run_id=r.run_id AND w.owner_id=?1 AND w.conversation_id=r.conversation_id
       AND w.state IN ('queued','claimed') AND w.created_at_ms+w.lifetime_ms>?2)
),
progress_signals AS (
 SELECT 'no_progress' AS code,'task' AS scope,r.task_id AS scope_id,r.conversation_id,
   json_array(r.run_id,r.dispatch_fence,r.state,r.progress_mark) AS generation,'run' AS source,
   r.run_id AS source_id,r.since_ms AS source_ms,NULL AS extra_source,NULL AS extra_id,NULL AS extra_ms,
   CASE WHEN r.lease_generation>=3 AND EXISTS(
     SELECT 1 FROM production_run_leases p WHERE p.run_id=r.run_id AND p.dispatch_fence=r.dispatch_fence
       AND p.generation>1 AND p.generation<r.lease_generation AND p.purpose='execution'
       AND p.lease_deadline_ms>=r.since_ms+r.age_ms+60000
       AND p.lease_deadline_ms<=r.lease_deadline_ms-?11
   ) AND EXISTS(SELECT 1 FROM production_run_leases p WHERE p.run_id=r.run_id
       AND p.generation=r.lease_generation AND p.dispatch_fence=r.dispatch_fence
       AND p.purpose='execution' AND p.lease_deadline_ms=r.lease_deadline_ms)
   THEN 'observed' ELSE 'observing' END AS detail
 FROM progress_clocks r WHERE r.since_ms+r.age_ms<=?2
)
