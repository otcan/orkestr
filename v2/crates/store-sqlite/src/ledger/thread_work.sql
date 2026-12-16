-- Every fact must belong to this conversation and owner. Never infer activity
-- from assignment, a recent edit, a pending timer or a completed provider run.
SELECT t.id,t.title,t.outcome,t.next_step,t.completion,l.goal_id,w.fields,
       /* TASK_STATUS */,
       (SELECT min(coalesce(q.expires_ms,9223372036854775807)) FROM ledger_requests q
         WHERE q.owner_id=t.owner_id AND q.conversation_id=t.conversation_id
           AND q.task_id=t.id AND q.blocking=1 AND q.state='open'
           AND (q.expires_ms IS NULL OR q.expires_ms>?3)
           AND NOT EXISTS(SELECT 1 FROM ledger_goal_proposals g WHERE g.request_id=q.id)) AS decision_until,
       EXISTS(SELECT 1 FROM ledger_progress_marks m
          WHERE m.owner_id=t.owner_id AND m.conversation_id=t.conversation_id
            AND m.subject_kind='task' AND m.subject_id=t.id AND m.verified=1
            AND m.kind='deliverable' AND m.occurred_ms<=?3
            AND m.occurred_ms=json_extract(t.completion,'$.completed_ms')) AS verified
FROM ledger_tasks t
LEFT JOIN ledger_task_goal_links l ON l.owner_id=t.owner_id AND l.task_id=t.id
LEFT JOIN ledger_work_fields w ON w.owner_id=t.owner_id AND w.conversation_id=t.conversation_id AND w.task_id=t.id
WHERE t.owner_id=?1 AND t.conversation_id=?2
  AND (t.lifecycle IN ('active','planned') OR
    (t.lifecycle='completed' AND t.updated_ms>?4 AND json_valid(t.completion)
     AND json_extract(t.completion,'$.completed_ms')>?4))
ORDER BY t.updated_ms DESC,t.id
