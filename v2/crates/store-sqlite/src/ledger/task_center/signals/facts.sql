, eligible AS MATERIALIZED (
 SELECT v.conversation_id,n.enrolled_ms
 FROM visible v JOIN ledger_enrollments n ON n.owner_id=?1 AND n.conversation_id=v.conversation_id
 WHERE (?3 IS NULL OR v.conversation_id=?3)
   AND NOT EXISTS(SELECT 1 FROM ledger_enrollment_policy p WHERE p.owner_id=?1
      AND p.conversation_id=v.conversation_id AND p.opted_out=1)
   AND NOT EXISTS(SELECT 1 FROM restricted_threads r WHERE r.owner_id=?1
      AND r.conversation_id=v.conversation_id AND r.enabled=1)
),
thread_facts AS MATERIALIZED (
 SELECT v.*,
   EXISTS(SELECT 1 FROM production_runs r WHERE r.owner_id=?1 AND r.conversation_id=v.conversation_id
     AND r.state IN ('starting','running','awaiting_acceptance','cancel_requested'))
   OR EXISTS(SELECT 1 FROM execution_windows w WHERE w.owner_id=?1 AND w.conversation_id=v.conversation_id
     AND w.state IN ('opening','active','retiring') AND w.state<>'closed') AS live_run,
   EXISTS(SELECT 1 FROM reasoning_inbox i WHERE i.conversation_id=v.conversation_id
     AND i.state IN ('queued','claimed')
     AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
     AND NOT EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.event_id=i.event_id
       AND q.owner_id=?1 AND q.conversation_id=v.conversation_id AND q.state='withdrawn')
     AND NOT EXISTS(SELECT 1 FROM execution_window_open_failure_inputs f
       WHERE f.event_id=i.event_id AND f.owner_id=?1 AND f.conversation_id=v.conversation_id)
   ) OR EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.owner_id=?1
     AND q.conversation_id=v.conversation_id AND q.state='queued'
     AND EXISTS(SELECT 1 FROM reasoning_inbox i WHERE i.event_id=q.event_id
       AND i.conversation_id=q.conversation_id AND i.state IN ('queued','claimed'))
     AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=q.event_id)) AS runnable,
   EXISTS(SELECT 1 FROM ledger_continuations c INDEXED BY ledger_continuations_open
     WHERE c.owner_id=?1 AND c.conversation_id=v.conversation_id AND c.task_id IS NULL
       AND c.state IN ('pending','carried') AND c.message_id IS NULL
       AND (c.state='pending' OR EXISTS(SELECT 1 FROM production_runs p WHERE p.id=c.run_id
          AND p.owner_id=?1 AND p.conversation_id=v.conversation_id AND p.state IN ('starting','running')))
   ) AS thread_continuation,
   EXISTS(SELECT 1 FROM production_stop_boundaries b
      JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
      JOIN events cut ON cut.id=b.event_id AND cut.owner_id=b.owner_id AND cut.conversation_id=b.conversation_id
      WHERE b.owner_id=?1 AND b.conversation_id=v.conversation_id
        AND (({release_stop} AND {cut_ms}>?2-?5) OR b.event_id IN (SELECT value FROM json_each(?12)))
   ) AS release_cut,
   EXISTS(SELECT 1 FROM conversation_timer_pauses p WHERE p.owner_id=?1
     AND p.conversation_id=v.conversation_id AND p.pause_until_ms>?2) AS timers_paused,
   EXISTS(SELECT 1 FROM dormant_timers d WHERE d.owner_id=?1
       AND d.conversation_id=v.conversation_id AND d.state='enabled' AND d.next_due_ms IS NOT NULL
       AND NOT EXISTS(SELECT 1 FROM timer_policies p WHERE p.owner_id=d.owner_id
         AND p.namespace=d.namespace AND p.pause_until_ms>?2)) AS scheduled_timer,
   EXISTS(SELECT 1 FROM dormant_timers d JOIN dormant_timer_claims c
       ON c.owner_id=d.owner_id AND c.namespace=d.namespace AND c.generation=d.generation AND c.cancelled=0
       WHERE d.owner_id=?1 AND c.conversation_id=v.conversation_id AND d.state IN ('enabled','exhausted')
       AND NOT EXISTS(SELECT 1 FROM timer_outcomes o WHERE o.claim_id=c.claim_id
         AND o.owner_id=d.owner_id AND o.namespace=d.namespace)
       AND (c.due_ms>?2-?6 OR EXISTS(SELECT 1 FROM dormant_timer_inputs x
         JOIN reasoning_inbox i ON i.event_id=x.event_id AND i.conversation_id=c.conversation_id
         WHERE x.owner_id=d.owner_id AND x.claim_id=c.claim_id AND i.state IN ('queued','claimed')
           AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
           AND NOT EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.event_id=i.event_id
             AND q.owner_id=d.owner_id AND q.state='withdrawn')))) AS pending_timer
 FROM eligible v
),
tasks AS MATERIALIZED (
 SELECT t.*,f.fields,
   EXISTS(SELECT 1 FROM ledger_dependencies d WHERE d.owner_id=?1 AND d.task_id=t.id
     AND d.conversation_id=t.conversation_id AND d.kind='scheduled_time'
     AND d.state='waiting' AND d.until_ms>?2) AS future_wait,
   EXISTS(SELECT 1 FROM ledger_continuations c INDEXED BY ledger_continuations_by_task
     WHERE c.owner_id=?1 AND c.task_id=t.id AND c.conversation_id=t.conversation_id
       AND c.state IN ('pending','queued','carried','started')
       AND (
        (c.message_id IS NULL AND (c.state='pending' OR EXISTS (
          SELECT 1 FROM production_runs r WHERE r.id=c.run_id AND r.owner_id=?1
            AND r.conversation_id=t.conversation_id AND r.state IN ('starting','running','awaiting_acceptance'))))
        OR EXISTS(SELECT 1 FROM reasoning_inbox i WHERE i.message_id=c.message_id
         AND i.conversation_id=t.conversation_id AND i.state IN ('queued','claimed')
         AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
         AND NOT EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.event_id=i.event_id
           AND q.owner_id=?1 AND q.state='withdrawn'))
       ))
   OR EXISTS(SELECT 1 FROM ledger_system_continuations s INDEXED BY ledger_system_one_scheduled
     WHERE s.owner_id=?1 AND s.task_id=t.id AND s.conversation_id=t.conversation_id
       AND s.state='scheduled' AND s.cause='dependency_satisfied' AND s.deferral IS NULL) AS continuation
 FROM thread_facts v CROSS JOIN ledger_tasks t
 LEFT JOIN ledger_work_fields f ON f.owner_id=?1 AND f.task_id=t.id AND f.conversation_id=t.conversation_id
 WHERE t.owner_id=?1 AND t.conversation_id=v.conversation_id AND (?4 IS NULL OR t.id=?4)
   AND t.lifecycle<>'cancelled'
),
goals AS MATERIALIZED (
 SELECT g.*,f.fields,
    (SELECT e.sequence FROM ledger_goal_events e
     WHERE e.owner_id=?1 AND e.conversation_id=g.conversation_id AND e.goal_id=g.id
       AND e.event='goal.approved' AND e.actor='owner' ORDER BY e.sequence DESC LIMIT 1) AS approval
 FROM thread_facts v CROSS JOIN ledger_goals g
 LEFT JOIN ledger_work_fields f ON f.owner_id=?1 AND f.goal_id=g.id AND f.conversation_id=g.conversation_id
 WHERE ?4 IS NULL AND g.owner_id=?1 AND g.conversation_id=v.conversation_id
   AND json_extract(g.state,'$.status') NOT IN ('done','failed')
),
subjects AS MATERIALIZED (
 SELECT 'task' AS scope,t.id AS scope_id,t.conversation_id,t.fields,t.control='paused' AS paused,
        t.future_wait,t.continuation FROM tasks t WHERE t.lifecycle IN ('active','planned')
 UNION ALL
 SELECT 'goal',g.id,g.conversation_id,g.fields,json_extract(g.state,'$.status')='paused',0,0 FROM goals g
),
linked_runs AS MATERIALIZED (
 SELECT t.id AS task_id,t.conversation_id,t.lifecycle,l.run_id,l.linked_ms,r.id AS matched,
     r.state,r.role,r.provider_kind,r.event_id,r.message_id,r.scope_sequence,r.lease_generation,
     r.dispatch_fence,r.lease_deadline_ms
 FROM tasks t CROSS JOIN ledger_task_runs l
 LEFT JOIN production_runs r ON r.id=l.run_id AND r.owner_id=?1 AND r.conversation_id=t.conversation_id
 WHERE l.task_id=t.id AND l.owner_id=?1
)
