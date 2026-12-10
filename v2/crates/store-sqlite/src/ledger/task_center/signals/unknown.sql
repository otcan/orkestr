, unknown_signals AS (
 SELECT 'unknown_run' AS code,'task' AS scope,r.task_id AS scope_id,r.conversation_id,
   r.run_id AS generation,'run' AS source,r.run_id AS source_id,r.linked_ms AS source_ms,
   NULL AS extra_source,NULL AS extra_id,NULL AS extra_ms,NULL AS detail
 FROM linked_runs r WHERE r.lifecycle IN ('active','planned') AND r.matched IS NULL
 UNION ALL
 SELECT 'unknown_acceptance','task',r.task_id,r.conversation_id,r.run_id,'run',r.run_id,r.linked_ms,
   NULL,NULL,NULL,NULL
 FROM linked_runs r WHERE r.lifecycle IN ('active','planned') AND r.state='succeeded'
   AND NOT EXISTS(SELECT 1 FROM production_acceptances a WHERE a.run_id=r.run_id
      AND a.owner_id=?1 AND a.conversation_id=r.conversation_id)
 UNION ALL
 SELECT 'unknown_conflict','task',r.task_id,r.conversation_id,json_array(r.run_id,a.event_id),
   'run',r.run_id,r.linked_ms,'acceptance_event',a.event_id,
   cast(round(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER),NULL
 FROM linked_runs r JOIN production_acceptances a ON a.run_id=r.matched AND a.owner_id=?1
   AND a.conversation_id=r.conversation_id
 JOIN events e ON e.id=a.event_id AND e.owner_id=?1 AND e.conversation_id=r.conversation_id
 WHERE r.lifecycle IN ('active','planned') AND r.state<>'succeeded'
 UNION ALL
 SELECT 'unknown_receipt','task',t.id,t.conversation_id,cast(t.revision AS TEXT),
   'task',t.id,t.updated_ms,NULL,NULL,NULL,NULL
 FROM tasks t WHERE t.lifecycle='completed' AND coalesce(json_array_length(t.completion,'$.evidence'),0)=0
 UNION ALL
 SELECT 'unknown_goal','goal',g.id,g.conversation_id,
   json_array(g.approval,json_extract(g.state,'$.objective'),json_extract(g.state,'$.status')),
   CASE WHEN g.approval IS NULL THEN 'goal_record' ELSE 'receipt' END,
   CASE WHEN g.approval IS NULL THEN g.id ELSE 'goal:'||g.approval END,
   coalesce((SELECT occurred_ms FROM ledger_goal_events WHERE sequence=g.approval AND owner_id=?1),
      cast(json_extract(g.state,'$.as_of_ms') AS INTEGER),v.enrolled_ms),
   NULL,NULL,NULL,NULL
 FROM goals g JOIN thread_facts v ON v.conversation_id=g.conversation_id
 WHERE (g.approval IS NULL AND json_extract(g.state,'$.objective') IS NOT NULL)
   OR (g.approval IS NOT NULL AND json_extract(g.state,'$.status')='unknown')
 UNION ALL
 SELECT 'unknown_archive','conversation',v.conversation_id,v.conversation_id,
   json_array(s.row_sequence,s.cursor),'archive_source',cast(s.row_sequence AS TEXT),m.imported_at*1000,
   NULL,NULL,NULL,NULL
 FROM thread_facts v CROSS JOIN archived_history_sources s
 JOIN archived_history_messages m ON m.archive_sequence=(
   SELECT a.archive_sequence FROM archived_history_messages a WHERE a.source_row=s.row_sequence
   ORDER BY a.source_position DESC LIMIT 1)
 WHERE ?4 IS NULL AND s.owner_id=?1 AND s.conversation_id=v.conversation_id
   AND m.imported_at*1000<=?2-?13 AND v.enrolled_ms<=?2-?7
   AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.conversation_id=v.conversation_id)
   AND NOT EXISTS(SELECT 1 FROM goals g WHERE g.conversation_id=v.conversation_id)
)
