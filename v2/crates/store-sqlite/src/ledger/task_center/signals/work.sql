, owner_conditions AS (
 SELECT s.*,CASE WHEN j.type='object' THEN j.value END AS condition,e.sequence,e.id AS evidence_id,e.kind AS evidence_kind,
   e.source_id,e.source_ms,e.recorded_ms,e.receipt_sequence,e.goal_receipt_sequence
 FROM subjects s JOIN json_each(CASE WHEN json_valid(s.fields) THEN s.fields END,'$.wait.conditions') j
 JOIN json_each(CASE WHEN j.type='object' THEN j.value END,'$.evidence_ids') ref
 JOIN ledger_evidence_refs e ON e.owner_id=?1 AND e.id=ref.value AND e.conversation_id=s.conversation_id
   AND (CASE s.scope WHEN 'task' THEN e.task_id ELSE e.goal_id END)=s.scope_id
 WHERE json_extract(CASE WHEN j.type='object' THEN j.value END,'$.actor.kind')='owner'
   AND (e.receipt_sequence IS NOT NULL OR e.goal_receipt_sequence IS NOT NULL)
   AND e.sequence=(SELECT max(e2.sequence) FROM json_each(CASE WHEN j.type='object' THEN j.value END,'$.evidence_ids') r2
      JOIN ledger_evidence_refs e2 ON e2.owner_id=?1 AND e2.id=r2.value AND e2.conversation_id=s.conversation_id
      WHERE (CASE s.scope WHEN 'task' THEN e2.task_id ELSE e2.goal_id END)=s.scope_id
        AND (e2.receipt_sequence IS NOT NULL OR e2.goal_receipt_sequence IS NOT NULL))
   AND NOT EXISTS(SELECT 1 FROM ledger_requests r
     WHERE r.owner_id=?1 AND r.conversation_id=s.conversation_id
       AND (r.task_id IS NULL OR (s.scope='task' AND r.task_id=s.scope_id))
       AND r.question=json_extract(CASE WHEN j.type='object' THEN j.value END,'$.condition')
       AND ((r.state IN ('open','response_received') AND coalesce(r.expires_ms,?2+1)>?2)
            OR r.updated_ms>=e.recorded_ms))
),
dependencies AS (
 SELECT d.*,
    coalesce((SELECT json_extract(CASE WHEN j.type='object' THEN j.value END,'$.actor.kind')
      FROM json_each(CASE WHEN json_valid(t.fields) THEN t.fields END,'$.wait.conditions') j
      WHERE json_extract(CASE WHEN j.type='object' THEN j.value END,'$.condition')=d.description
      ORDER BY j.key LIMIT 1), json_extract(CASE WHEN json_valid(t.fields) THEN t.fields END,'$.responsible.kind')) AS party
 FROM tasks t CROSS JOIN ledger_dependencies d INDEXED BY ledger_dependencies_by_task
 WHERE d.task_id=t.id AND d.owner_id=?1 AND d.conversation_id=t.conversation_id
   AND d.state='waiting' AND t.lifecycle IN ('active','planned')
),
active_asks AS MATERIALIZED (
 SELECT a.* FROM eligible v CROSS JOIN thread_asks a INDEXED BY thread_asks_pair
 JOIN production_runs r ON r.id=a.source_run_id AND r.owner_id=?1 AND r.conversation_id=v.conversation_id
 WHERE a.owner_id=?1 AND a.source_conversation_id=v.conversation_id
   AND a.target_conversation_id IN (SELECT value FROM json_each(?3,'$.visible'))
   AND NOT EXISTS(SELECT 1 FROM owner_input_retirements r WHERE r.owner_id=?1
      AND r.conversation_id=a.target_conversation_id AND r.event_id=a.input_event_id)
),
ask_links AS (
 SELECT DISTINCT a.id,s.scope,s.scope_id
 FROM active_asks a JOIN ledger_evidence_refs e ON e.owner_id=?1 AND e.conversation_id=a.source_conversation_id
   AND ((e.kind='thread_ask' AND e.source_id=a.id) OR (e.kind='message' AND e.source_id=a.reply_message_id))
 JOIN subjects s ON s.conversation_id=a.source_conversation_id
   AND ((s.scope='task' AND e.task_id=s.scope_id) OR (s.scope='goal' AND e.goal_id=s.scope_id))
),
dependency_asks AS (
 SELECT d.id AS dependency_id,a.id,a.reply_message_id,a.collected_run_id,a.created_ms,a.returned_ms,
   row_number() OVER (PARTITION BY d.id ORDER BY e.sequence DESC,a.id) AS position
 FROM dependencies d JOIN tasks t ON t.id=d.task_id
 JOIN json_each(CASE WHEN json_valid(t.fields) THEN t.fields END,'$.wait.conditions') j ON json_extract(CASE WHEN j.type='object' THEN j.value END,'$.condition')=d.description
 JOIN json_each(CASE WHEN j.type='object' THEN j.value END,'$.evidence_ids') ref
 JOIN ledger_evidence_refs e ON e.owner_id=?1 AND e.id=ref.value AND e.conversation_id=d.conversation_id
   AND e.task_id=d.task_id AND e.kind IN ('thread_ask','message')
 JOIN active_asks a ON a.source_conversation_id=e.conversation_id
   AND ((e.kind='thread_ask' AND a.id=e.source_id) OR (e.kind='message' AND a.reply_message_id=e.source_id))
),
timer_checks AS (
 SELECT d.id AS dependency_id,c.claim_id,c.due_ms,
    (c.cancelled=0 AND c.generation=timer.generation AND timer.state IN ('enabled','exhausted')
       AND o.claim_id IS NULL AND (i.state IN ('queued','claimed') OR r.state IN ('starting','running'))
       AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)) AS pending,
    row_number() OVER (PARTITION BY d.id ORDER BY c.generation DESC,c.claim_id) AS position
 FROM dependencies d JOIN linked_runs r ON r.task_id=d.task_id AND r.conversation_id=d.conversation_id
 JOIN dormant_timer_inputs x ON x.event_id=r.event_id AND x.owner_id=?1 AND x.message_id=r.message_id
 JOIN dormant_timer_claims c ON c.claim_id=x.claim_id AND c.owner_id=?1 AND c.conversation_id=d.conversation_id
   AND c.due_ms=d.until_ms
 JOIN dormant_timers timer ON timer.owner_id=?1 AND timer.namespace=c.namespace
 JOIN reasoning_inbox i ON i.event_id=x.event_id AND i.conversation_id=d.conversation_id
 LEFT JOIN timer_outcomes o ON o.owner_id=?1 AND o.claim_id=c.claim_id AND o.namespace=c.namespace
 WHERE d.kind='scheduled_time'
),
open_goals AS (
 SELECT g.*,e.occurred_ms
 FROM goals g JOIN ledger_goal_events e ON e.sequence=g.approval AND e.owner_id=?1
 JOIN eligible v ON v.conversation_id=g.conversation_id
 WHERE json_extract(g.state,'$.status') IN ('active','paused')
   AND nullif(trim(json_extract(g.state,'$.objective')),'') IS NOT NULL
   AND max(e.occurred_ms,v.enrolled_ms)<=?2-?7
   AND NOT EXISTS(SELECT 1 FROM ledger_tasks t WHERE t.owner_id=?1
      AND t.conversation_id=g.conversation_id AND t.lifecycle IN ('active','planned'))
   AND NOT EXISTS(SELECT 1 FROM ledger_requests r WHERE r.owner_id=?1
      AND r.conversation_id=g.conversation_id AND r.state IN ('open','response_received')
      AND coalesce(r.expires_ms,?2+1)>?2)
   AND NOT EXISTS(SELECT 1 FROM active_asks a WHERE a.source_conversation_id=g.conversation_id
      AND a.outcome IS NULL)
),
owner_signals AS (
 SELECT DISTINCT 'owner_card' AS code,scope,scope_id,conversation_id,
   json_array(evidence_id,json_extract(condition,'$.condition')) AS generation,
   evidence_kind AS source,source_id,source_ms,'receipt' AS extra_source,
   CASE WHEN receipt_sequence IS NULL THEN 'goal:'||goal_receipt_sequence
        ELSE cast(receipt_sequence AS TEXT) END AS extra_id,
   recorded_ms AS extra_ms,NULL AS detail
 FROM owner_conditions
 WHERE max(recorded_ms,coalesce(CASE scope
   WHEN 'task' THEN (
     SELECT e.occurred_ms FROM ledger_events e
     WHERE e.entity_id=scope_id AND e.owner_id=?1 AND e.conversation_id=owner_conditions.conversation_id
       AND e.entity='task' AND e.event='work.fields.update' ORDER BY e.sequence DESC LIMIT 1)
   WHEN 'goal' THEN (
     SELECT e.occurred_ms FROM ledger_goal_events e
     WHERE e.goal_id=scope_id AND e.owner_id=?1 AND e.conversation_id=owner_conditions.conversation_id
       AND e.event='work.fields.update' ORDER BY e.sequence DESC LIMIT 1)
 END,recorded_ms))<=?2-?6
),
wait_signals AS (
 SELECT CASE WHEN d.kind='scheduled_time' OR (d.kind='fact' AND d.party='external') THEN 'external' ELSE 'agent_dependency' END AS code,
   'task' AS scope,d.task_id AS scope_id,d.conversation_id,
   json_array(d.id,d.updated_ms,d.party,CASE WHEN d.kind='fact' AND d.party='external'
     THEN json_extract(CASE WHEN json_valid(t.fields) THEN t.fields END,'$.next_check') END) AS generation,
   'dependency' AS source,d.id AS source_id,d.created_ms AS source_ms,
   CASE WHEN tc.claim_id IS NOT NULL THEN 'timer_claim'
        WHEN a.reply_message_id IS NOT NULL THEN 'message' WHEN a.collected_run_id IS NOT NULL
        THEN 'run' WHEN a.id IS NOT NULL THEN 'thread_ask' END AS extra_source,
   coalesce(tc.claim_id,a.reply_message_id,a.collected_run_id,a.id) AS extra_id,
   coalesce(tc.due_ms,a.returned_ms,a.created_ms) AS extra_ms,
   CASE WHEN tc.pending THEN 'timer_pending'
        WHEN d.kind='scheduled_time' THEN cast(d.until_ms AS TEXT) END AS detail
 FROM dependencies d JOIN tasks t ON t.id=d.task_id
 LEFT JOIN dependency_asks a ON a.dependency_id=d.id AND a.position=1
 LEFT JOIN timer_checks tc ON tc.dependency_id=d.id AND tc.position=1
 WHERE d.kind IN ('scheduled_time','task_outcome') OR (d.kind='fact' AND (d.party IN ('external','agent','thread') OR (coalesce(d.party,'unknown')='unknown' AND a.id IS NOT NULL)))
 UNION ALL
 SELECT 'agent_ask',coalesce(l.scope,'conversation'),coalesce(l.scope_id,a.source_conversation_id),
   a.source_conversation_id,a.id,'thread_ask',a.id,a.created_ms,NULL,NULL,NULL,NULL
 FROM active_asks a LEFT JOIN ask_links l ON l.id=a.id
 WHERE a.outcome IS NULL AND a.returned_ms IS NULL AND ?4 IS NULL
 UNION ALL
 SELECT 'agent_ask',l.scope,l.scope_id,a.source_conversation_id,a.id,'thread_ask',a.id,a.created_ms,
   NULL,NULL,NULL,NULL
 FROM active_asks a JOIN ask_links l ON l.id=a.id
 WHERE a.outcome IS NULL AND a.returned_ms IS NULL AND ?4 IS NOT NULL
),
objective_signals AS (
 SELECT 'missing_task' AS code,'goal' AS scope,g.id AS scope_id,g.conversation_id,
   cast(g.approval AS TEXT) AS generation,'receipt' AS source,'goal:'||g.approval AS source_id,
   g.occurred_ms AS source_ms,NULL AS extra_source,NULL AS extra_id,NULL AS extra_ms,NULL AS detail
 FROM open_goals g
 UNION ALL
 SELECT 'finished','task',t.id,t.conversation_id,r.run_id,'run',r.run_id,r.linked_ms,
   NULL,NULL,NULL,NULL
 FROM tasks t JOIN linked_runs r ON r.task_id=t.id AND r.role='deep' AND r.state='succeeded'
 JOIN production_acceptances a ON a.run_id=r.run_id AND a.owner_id=?1 AND a.conversation_id=t.conversation_id
 JOIN events e ON e.id=a.event_id AND e.owner_id=?1 AND e.conversation_id=t.conversation_id
 WHERE max(r.linked_ms,{accepted_ms})<=?2-?6
   AND t.lifecycle='active' AND nullif(trim(t.next_step),'') IS NULL
   AND NOT EXISTS(SELECT 1 FROM linked_runs n WHERE n.task_id=t.id
      AND (n.linked_ms,n.linked_order)>(r.linked_ms,r.linked_order))
   AND NOT EXISTS(SELECT 1 FROM ledger_requests q INDEXED BY ledger_requests_by_task WHERE q.owner_id=?1
      AND q.task_id=t.id AND q.conversation_id=t.conversation_id AND q.state IN ('open','response_received')
      AND coalesce(q.expires_ms,?2+1)>?2)
   AND NOT EXISTS(SELECT 1 FROM dependencies d WHERE d.task_id=t.id AND d.kind<>'scheduled_time')
   AND NOT EXISTS(SELECT 1 FROM ask_links l JOIN active_asks x ON x.id=l.id
      WHERE l.scope='task' AND l.scope_id=t.id AND x.outcome IS NULL)
 UNION ALL
 SELECT 'finished','goal',g.id,g.conversation_id,json_array(g.approval,p.id),
   'run',p.id,{accepted_ms},
   'receipt','goal:'||g.approval,g.occurred_ms,NULL
 FROM open_goals g JOIN production_runs p ON p.id=(
   SELECT r.id FROM production_runs r WHERE r.owner_id=?1 AND r.conversation_id=g.conversation_id
     AND r.role='deep' ORDER BY r.scope_sequence DESC,r.rowid DESC LIMIT 1)
 JOIN production_acceptances a ON a.run_id=p.id AND a.owner_id=?1 AND a.conversation_id=g.conversation_id
 JOIN events e ON e.id=a.event_id AND e.owner_id=?1 AND e.conversation_id=g.conversation_id
 WHERE p.state='succeeded' AND {accepted_ms} BETWEEN g.occurred_ms AND ?2-?6
   AND (p.id=g.last_agent_run_id OR EXISTS(
     SELECT 1 FROM linked_runs r JOIN ledger_work_fields f ON f.owner_id=?1 AND f.task_id=r.task_id
     WHERE r.run_id=p.id AND r.matched=p.id AND f.conversation_id=g.conversation_id AND f.linked_goal_id=g.id
   ) OR EXISTS(SELECT 1 FROM linked_runs r JOIN json_each(g.state,'$.linked_task_ids') t ON t.value=r.task_id
     WHERE r.run_id=p.id AND r.matched=p.id AND r.conversation_id=g.conversation_id))
)
