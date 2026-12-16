WITH run AS (
 SELECT owner_id,conversation_id,id,message_id FROM production_runs WHERE id=?1
), tasks AS (
 SELECT l.task_id FROM run r JOIN ledger_task_runs l ON l.owner_id=r.owner_id AND l.run_id=r.id
 UNION
 SELECT l.task_id FROM run r JOIN ledger_turn_affected_tasks l ON l.run_id=r.id
 UNION
 SELECT l.task_id FROM run r JOIN ledger_task_message_links l ON l.owner_id=r.owner_id AND l.message_id=r.message_id
 UNION
 SELECT l.task_id FROM run r JOIN ledger_continuations l
  ON l.owner_id=r.owner_id AND l.conversation_id=r.conversation_id AND l.message_id=r.message_id
 UNION
 SELECT l.task_id FROM run r JOIN ledger_system_continuations l
  ON l.owner_id=r.owner_id AND l.conversation_id=r.conversation_id AND l.message_id=r.message_id
)
SELECT 'task',t.id FROM tasks
 JOIN ledger_tasks t ON t.id=tasks.task_id
 JOIN run r ON t.owner_id=r.owner_id AND t.conversation_id=r.conversation_id
UNION
SELECT 'mandate',s.goal_id || ':' || s.message_id FROM tasks
 JOIN ledger_work_authority_sources s ON s.task_id=tasks.task_id
 JOIN run r ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id
UNION
SELECT 'goal',e.goal_id FROM run r JOIN ledger_goal_events e
 ON e.owner_id=r.owner_id AND e.conversation_id=r.conversation_id AND e.agent_run_id=r.id
 WHERE e.goal_id IS NOT NULL
