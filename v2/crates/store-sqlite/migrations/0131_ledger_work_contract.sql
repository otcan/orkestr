-- A checked source for a task's original mandate. Authorship and permission
-- checks stay with the existing task, goal link, message and admission paths.
CREATE TABLE ledger_work_authority_sources (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT PRIMARY KEY NOT NULL,
 goal_id TEXT NOT NULL,
 message_id TEXT NOT NULL REFERENCES messages(id),
 FOREIGN KEY(task_id,owner_id) REFERENCES ledger_tasks(id,owner_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);

CREATE TABLE ledger_work_briefs (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 revision INTEGER NOT NULL CHECK(revision>0),
 approach TEXT,
 lesson TEXT,
 constraints TEXT,
 PRIMARY KEY(owner_id,conversation_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);

-- Context for an exact request revision. The request and its source receipts
-- remain responsible for identity, response, blocking and delivery state.
CREATE TABLE ledger_work_attention (
 owner_id TEXT NOT NULL,
 request_id TEXT NOT NULL,
 request_revision INTEGER NOT NULL CHECK(request_revision>0),
 affected_action TEXT,
 resurface_when TEXT,
 PRIMARY KEY(owner_id,request_id,request_revision),
 FOREIGN KEY(request_id,owner_id) REFERENCES ledger_requests(id,owner_id)
);

CREATE INDEX ledger_events_by_thread ON ledger_events(owner_id,conversation_id,sequence);
CREATE INDEX ledger_goal_events_by_thread ON ledger_goal_events(owner_id,conversation_id,sequence);
CREATE INDEX ledger_turn_disposition_events_by_thread ON ledger_turn_disposition_events(owner_id,conversation_id,sequence);
