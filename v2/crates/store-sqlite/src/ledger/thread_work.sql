-- Every fact must belong to this conversation and owner. Never infer activity
-- from assignment, a recent edit, a pending timer or a completed provider run.
SELECT t.id,t.title,t.outcome,t.lifecycle,t.control,t.next_step,t.completion,
       l.goal_id,w.fields,d.kind AS dependency_kind,d.description,d.until_ms,
       (SELECT min(coalesce(q.expires_ms,9223372036854775807)) FROM ledger_requests q
         WHERE q.owner_id=t.owner_id AND q.conversation_id=t.conversation_id
           AND q.task_id=t.id AND q.blocking=1 AND q.state='open'
           AND (q.expires_ms IS NULL OR q.expires_ms>?3)
           AND NOT EXISTS(SELECT 1 FROM ledger_goal_proposals g WHERE g.request_id=q.id)) AS decision_until,
       (SELECT max(r.lease_deadline_ms) FROM ledger_task_runs x
          -- Keep SQLite on the task's run links first. Starting with the
          -- entire conversation history repeats that read for every task.
          CROSS JOIN production_runs r ON r.id=x.run_id AND r.owner_id=x.owner_id
          JOIN production_run_leases p ON p.run_id=r.id AND p.generation=r.lease_generation
            AND p.dispatch_fence=r.dispatch_fence AND p.purpose='execution'
            AND p.lease_deadline_ms=r.lease_deadline_ms
          WHERE x.owner_id=t.owner_id AND x.task_id=t.id AND r.conversation_id=t.conversation_id
            AND r.state='running' AND r.lease_deadline_ms>?3
            AND NOT EXISTS(SELECT 1 FROM production_acceptances a WHERE a.run_id=r.id)) AS live_until,
       EXISTS(SELECT 1 FROM ledger_progress_marks m
          WHERE m.owner_id=t.owner_id AND m.conversation_id=t.conversation_id
            AND m.subject_kind='task' AND m.subject_id=t.id AND m.verified=1
            AND m.kind='deliverable' AND m.occurred_ms<=?3
            AND m.occurred_ms=json_extract(t.completion,'$.completed_ms')) AS verified,
       (SELECT min(s.due_ms) FROM ledger_system_continuations s
          WHERE s.task_id=t.id AND s.owner_id=t.owner_id AND s.conversation_id=t.conversation_id
            AND s.state='scheduled' AND s.task_epoch=t.eligibility_epoch AND s.deferral IS NULL) AS scheduled
FROM ledger_tasks t
LEFT JOIN ledger_task_goal_links l ON l.owner_id=t.owner_id AND l.task_id=t.id
LEFT JOIN ledger_work_fields w ON w.owner_id=t.owner_id AND w.conversation_id=t.conversation_id AND w.task_id=t.id
LEFT JOIN ledger_dependencies d ON d.id=(
    SELECT x.id FROM ledger_dependencies x WHERE x.owner_id=t.owner_id AND x.conversation_id=t.conversation_id
      AND x.task_id=t.id AND x.state='waiting' ORDER BY x.kind='scheduled_time',x.created_ms,x.id LIMIT 1)
WHERE t.owner_id=?1 AND t.conversation_id=?2
  AND (t.lifecycle IN ('active','planned') OR
    (t.lifecycle='completed' AND t.updated_ms>?4 AND json_valid(t.completion)
     AND json_extract(t.completion,'$.completed_ms')>?4))
ORDER BY t.updated_ms DESC,t.id
