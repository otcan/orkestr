WITH scope AS (
 SELECT owner_id,conversation_id,id,message_id,scope_sequence FROM production_runs WHERE id=?1
), sources AS (
 SELECT owner_id,conversation_id,message_id FROM scope
 UNION
 SELECT r.owner_id,r.conversation_id,i.message_id FROM scope r
 JOIN reasoning_inbox i ON i.conversation_id=r.conversation_id
  AND i.admitted_run_id=r.id AND i.state='consumed' AND i.sequence>=r.scope_sequence
 UNION
 SELECT r.owner_id,r.conversation_id,s.message_id FROM scope r
 JOIN production_steering s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id
  AND s.run_id=r.id AND s.state='acknowledged'
), associated AS (
 SELECT l.task_id FROM scope r JOIN ledger_task_runs l ON l.owner_id=r.owner_id AND l.run_id=r.id
 UNION
 SELECT l.task_id FROM sources r JOIN ledger_task_message_links l
  ON l.owner_id=r.owner_id AND l.message_id=r.message_id
 UNION
 SELECT l.task_id FROM sources r JOIN ledger_continuations l
  ON l.owner_id=r.owner_id AND l.conversation_id=r.conversation_id
  AND l.message_id=r.message_id AND l.task_id IS NOT NULL
 UNION
 SELECT l.task_id FROM sources r JOIN ledger_system_continuations l
  ON l.owner_id=r.owner_id AND l.conversation_id=r.conversation_id
  AND l.message_id=r.message_id AND l.state='admitted'
)
INSERT OR IGNORE INTO ledger_turn_affected_tasks(run_id,task_id)
 SELECT r.id,t.id FROM scope r JOIN associated l
 JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=r.owner_id AND t.conversation_id=r.conversation_id;
