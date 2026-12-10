-- Task relationships. Owner edits and registration provenance use ledger_events.
CREATE TABLE ledger_task_goal_links (
 owner_id TEXT NOT NULL,
 task_id TEXT NOT NULL PRIMARY KEY,
 goal_id TEXT NOT NULL REFERENCES ledger_goals(id),
 set_by TEXT NOT NULL CHECK(set_by IN ('owner','agent')),
 set_ms INTEGER NOT NULL,
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id)
);
CREATE INDEX ledger_task_goal_links_by_goal ON ledger_task_goal_links(owner_id,goal_id,task_id);

CREATE TABLE ledger_task_message_links (
 owner_id TEXT NOT NULL,
 message_id TEXT NOT NULL REFERENCES messages(id),
 task_id TEXT NOT NULL,
 origin TEXT NOT NULL CHECK(origin IN ('owner','agent','intake','auto')),
 created_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,message_id,task_id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id)
);
CREATE INDEX ledger_task_message_links_by_task ON ledger_task_message_links(owner_id,task_id,created_ms,message_id);
