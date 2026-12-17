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
SELECT t.id FROM tasks
 JOIN ledger_tasks t ON t.id=tasks.task_id
 JOIN run r ON t.owner_id=r.owner_id AND t.conversation_id=r.conversation_id
