, run_failures AS (
 SELECT v.conversation_id,r.id,r.scope_sequence,r.rowid AS run_order,r.role,
   (SELECT d.parent_run_id FROM worker_provider_delegations d
      WHERE d.id=r.worker_delegation_id AND d.owner_id=?1 AND d.conversation_id=v.conversation_id) AS parent_run_id,
   coalesce(f.cause,l.cause,CASE WHEN w.run_id IS NOT NULL THEN 'worker_lost' END,'run_failed') AS cause,
   coalesce(f.failed_at_ms,l.failed_at_ms,w.failed_at_ms,{failure_ms},{input_ms}) AS occurred_ms
 FROM eligible v CROSS JOIN production_runs r
 LEFT JOIN production_run_failures f ON f.run_id=r.id
 LEFT JOIN production_run_lapses l ON l.run_id=r.id AND l.owner_id=?1 AND l.conversation_id=v.conversation_id
 LEFT JOIN production_run_lost_failures w ON w.run_id=r.id
 JOIN events input ON input.id=r.event_id AND input.owner_id=?1 AND input.conversation_id=v.conversation_id
 LEFT JOIN events failure ON failure.id=(SELECT o.event_id FROM production_observations o
    WHERE o.run_id=r.id AND o.receipt_state='failed' ORDER BY o.run_sequence DESC LIMIT 1)
    AND failure.owner_id=?1 AND failure.conversation_id=v.conversation_id
 WHERE r.owner_id=?1 AND r.conversation_id=v.conversation_id
   AND (?4 IS NULL OR EXISTS(
      SELECT 1 FROM linked_runs lr WHERE lr.run_id=r.id AND lr.conversation_id=v.conversation_id))
   AND (f.run_id IS NOT NULL OR l.run_id IS NOT NULL OR w.run_id IS NOT NULL OR r.state='failed')
   AND coalesce(f.failed_at_ms,l.failed_at_ms,w.failed_at_ms,{failure_ms},{input_ms})>=v.enrolled_ms
   AND NOT EXISTS(SELECT 1 FROM reasoning_inbox i WHERE i.event_id=r.event_id
      AND i.conversation_id=v.conversation_id AND i.state='retired')
   AND NOT EXISTS(SELECT 1 FROM owner_input_retirements o WHERE o.owner_id=?1
      AND o.conversation_id=v.conversation_id AND o.event_id=r.event_id)
   AND NOT EXISTS(SELECT 1 FROM production_cancellations sc WHERE sc.run_id=r.id
      AND r.role='deep' AND NOT {release_stop})
   AND NOT EXISTS(SELECT 1 FROM production_held_inputs h
     JOIN production_stop_boundaries b ON b.event_id=h.boundary_event_id AND b.owner_id=?1
        AND b.conversation_id=v.conversation_id
     JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
     WHERE h.event_id=r.event_id AND h.conversation_id=v.conversation_id AND NOT {release_stop})
   AND NOT EXISTS(SELECT 1 FROM production_stop_boundaries b
      JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
      WHERE b.owner_id=?1 AND b.conversation_id=v.conversation_id
        AND b.through_scope_sequence>=r.scope_sequence AND NOT {release_stop})
   AND NOT EXISTS(SELECT 1 FROM production_runs n WHERE n.owner_id=?1
      AND n.conversation_id=r.conversation_id AND n.id<>r.id
      AND n.event_id=r.event_id AND n.role=r.role AND n.rowid>r.rowid AND r.role<>'worker')
),
inbox_faults AS (
 SELECT v.conversation_id,i.message_id,i.event_id,i.sequence,{input_ms} AS occurred_ms,
   f.id AS failed_open,f.reconciled_at_ms,q.request_key AS intent,q.state AS intent_state,
   q.withdrawal,disposition.reason AS refusal,h.event_id IS NOT NULL AS held,
   (retry.claim_id IS NOT NULL AND q.request_key GLOB 'cut-retry:*:'||retry.claim_id
      AND q.input_request_key='timer:'||retry.claim_id) AS is_retry,
   c.task_id AS continuation_task
 FROM eligible v CROSS JOIN reasoning_inbox i INDEXED BY reasoning_inbox_active_sequence
 JOIN events input ON input.id=i.event_id AND input.owner_id=?1 AND input.conversation_id=v.conversation_id
 LEFT JOIN execution_window_queue q ON q.event_id=i.event_id AND q.owner_id=?1 AND q.conversation_id=v.conversation_id
 LEFT JOIN production_held_inputs h ON h.event_id=i.event_id AND h.conversation_id=v.conversation_id
 LEFT JOIN production_stop_boundaries b ON b.event_id=h.boundary_event_id AND b.owner_id=?1
    AND b.conversation_id=v.conversation_id
 LEFT JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
 LEFT JOIN cut_timer_retry_dispositions disposition ON disposition.event_id=i.event_id
 LEFT JOIN dormant_timer_inputs retry ON retry.event_id=i.event_id AND retry.owner_id=?1 AND retry.message_id=i.message_id
 LEFT JOIN execution_window_open_failures f ON f.id=(
    SELECT f2.id FROM execution_window_open_failure_inputs a
    JOIN execution_window_open_failures f2 ON f2.id=a.failure_id AND f2.window_id=a.window_id
      AND f2.owner_id=?1 AND f2.conversation_id=v.conversation_id
    WHERE a.event_id=i.event_id AND a.message_id=i.message_id AND a.owner_id=?1
      AND a.conversation_id=v.conversation_id
    ORDER BY f2.generation DESC LIMIT 1)
 LEFT JOIN ledger_continuations c ON c.id=(
    SELECT c2.id FROM ledger_continuations c2 INDEXED BY ledger_continuations_by_message
    WHERE c2.owner_id=?1 AND c2.conversation_id=v.conversation_id AND c2.message_id=i.message_id
      AND c2.state NOT IN ('cancelled','finished') ORDER BY c2.updated_ms DESC,c2.id DESC LIMIT 1)
 WHERE i.conversation_id=v.conversation_id AND i.state IN ('queued','claimed')
   AND coalesce(f.reconciled_at_ms,{input_ms})>=v.enrolled_ms
   AND (h.event_id IS NULL OR {release_stop})
   AND NOT EXISTS(SELECT 1 FROM production_stop_boundaries other
      JOIN production_cancellations sc ON sc.event_id=other.event_id AND sc.run_id=other.run_id
      WHERE other.owner_id=?1 AND other.conversation_id=v.conversation_id
        AND other.through_scope_sequence>=i.sequence AND NOT {release_stop})
   AND (disposition.event_id IS NOT NULL OR f.id IS NOT NULL OR q.state='withdrawn')
   AND NOT EXISTS(SELECT 1 FROM execution_windows w WHERE w.owner_id=?1 AND w.conversation_id=v.conversation_id
     AND w.input_event_id=i.event_id AND w.state IN ('opening','active','retiring'))
   AND NOT EXISTS(SELECT 1 FROM dormant_timer_inputs x JOIN dormant_timer_claims tc ON tc.claim_id=x.claim_id
     JOIN dormant_timers d ON d.owner_id=x.owner_id AND d.namespace=x.namespace
     WHERE x.event_id=i.event_id AND x.owner_id=?1
       AND (tc.cancelled=1 OR tc.generation<>d.generation OR d.state NOT IN ('enabled','exhausted')
         OR EXISTS(SELECT 1 FROM timer_outcomes o WHERE o.owner_id=?1 AND o.claim_id=tc.claim_id)))
),
failure_signals AS (
 SELECT 'run_failure' AS code,CASE WHEN l.task_id IS NULL THEN 'conversation' ELSE 'task' END AS scope,
    coalesce(l.task_id,f.conversation_id) AS scope_id,f.conversation_id,f.id AS generation,'run' AS source,
    f.id AS source_id,f.occurred_ms AS source_ms,NULL AS extra_source,NULL AS extra_id,NULL AS extra_ms,
    f.cause AS detail
 FROM run_failures f LEFT JOIN linked_runs l ON l.matched=f.id AND l.conversation_id=f.conversation_id
 WHERE ((?4 IS NULL AND (l.task_id IS NOT NULL OR NOT EXISTS(
        SELECT 1 FROM ledger_task_runs x WHERE x.run_id=f.id AND x.owner_id=?1)))
       OR l.task_id IN (SELECT value FROM json_each(?4)))
   AND (l.task_id IS NULL OR (l.lifecycle IN ('active','planned') AND NOT EXISTS(
      SELECT 1 FROM linked_runs n WHERE n.task_id=l.task_id AND n.matched IS NOT NULL AND n.role=l.role
        AND (n.linked_ms,n.linked_order)>(l.linked_ms,l.linked_order)
        AND n.state IN ('starting','running','awaiting_acceptance','succeeded'))))
   AND (l.task_id IS NOT NULL OR f.role<>'worker' OR f.occurred_ms>?2-?14)
   AND (l.task_id IS NOT NULL OR NOT EXISTS(
      SELECT 1 FROM production_acceptances a JOIN production_runs n ON n.id=a.run_id
      LEFT JOIN events accepted ON accepted.id=a.event_id AND accepted.owner_id=?1
        AND accepted.conversation_id=f.conversation_id
      WHERE a.owner_id=?1 AND a.conversation_id=f.conversation_id
        AND n.owner_id=?1 AND n.conversation_id=f.conversation_id
        AND ((f.role<>'worker' AND n.role=f.role AND n.scope_sequence>f.scope_sequence)
          OR (f.role='worker' AND {recovery_ms}>=f.occurred_ms AND (
                (n.role='worker' AND n.rowid>f.run_order)
                OR (n.role='deep' AND n.scope_sequence>f.scope_sequence)
                OR n.id=f.parent_run_id)))))
 UNION ALL
 SELECT CASE WHEN f.refusal IS NOT NULL THEN 'retry_refused' WHEN f.is_retry
       AND f.intent_state='queued' THEN 'retry_recorded'
       WHEN f.failed_open IS NOT NULL THEN 'failed_open' ELSE 'withdrawn' END,
    CASE WHEN f.continuation_task IS NULL THEN 'conversation' ELSE 'task' END,
    coalesce(f.continuation_task,f.conversation_id),f.conversation_id,
    json_array(f.event_id,f.failed_open,CASE WHEN f.is_retry THEN f.intent END),
    CASE WHEN f.refusal IS NOT NULL THEN 'cut_retry_disposition'
         WHEN f.failed_open IS NOT NULL THEN 'window_open_failure' ELSE 'inbox_event' END,
    CASE WHEN f.refusal IS NULL THEN coalesce(f.failed_open,f.event_id) ELSE f.event_id END,
    coalesce(f.reconciled_at_ms,f.occurred_ms),
    CASE WHEN f.refusal IS NOT NULL AND f.failed_open IS NOT NULL THEN 'window_open_failure'
         WHEN f.failed_open IS NOT NULL THEN 'inbox_event' END,
    CASE WHEN f.refusal IS NOT NULL THEN f.failed_open WHEN f.failed_open IS NOT NULL THEN f.event_id END,
    f.occurred_ms,
    CASE WHEN f.held THEN 'held' ELSE f.withdrawal END
 FROM inbox_faults f
 WHERE (?4 IS NULL OR f.continuation_task IN (SELECT value FROM json_each(?4)))
   AND (f.continuation_task IS NULL OR EXISTS(
      SELECT 1 FROM subjects s WHERE s.scope='task' AND s.scope_id=f.continuation_task
       AND s.conversation_id=f.conversation_id))
 UNION ALL
 SELECT 'continuation_failed','task',t.id,t.conversation_id,json_array(c.id,c.updated_ms,c.hold),
   CASE WHEN m.id IS NOT NULL THEN 'message' ELSE 'request' END,
   coalesce(m.id,q.id),c.updated_ms,'task',t.id,t.created_ms,c.hold
 FROM tasks t JOIN ledger_continuations c INDEXED BY ledger_continuations_by_task ON c.task_id=t.id
 LEFT JOIN messages m ON m.id=c.message_id AND m.owner_id=?1 AND m.conversation_id=t.conversation_id
 LEFT JOIN reasoning_inbox i ON i.message_id=m.id AND i.conversation_id=m.conversation_id
 LEFT JOIN ledger_requests q ON q.id=c.request_id AND q.owner_id=?1 AND q.conversation_id=t.conversation_id
 WHERE c.owner_id=?1 AND c.conversation_id=t.conversation_id AND c.state='held'
   AND c.hold IN ('source_superseded','no_source_run','conversation_unavailable','needs_owner_session')
   AND t.lifecycle IN ('active','planned')
   AND (i.state IN ('queued','claimed') OR (c.message_id IS NULL AND q.id IS NOT NULL))
   AND NOT EXISTS(SELECT 1 FROM ledger_continuations n INDEXED BY ledger_continuations_by_task
      WHERE n.task_id=t.id AND n.owner_id=?1 AND n.conversation_id=t.conversation_id
        AND n.request_id IS c.request_id AND n.state IN ('pending','queued','carried','started','finished')
        AND (n.updated_ms,n.id)>(c.updated_ms,c.id))
   AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
   AND NOT EXISTS(SELECT 1 FROM inbox_faults f WHERE f.event_id=i.event_id)
)
