-- Sequence of the conversation when the owner stopped this timer.
CREATE TABLE agent_timer_terminal_cuts (
 owner_id TEXT NOT NULL, namespace TEXT NOT NULL,
 scope_sequence INTEGER NOT NULL CHECK(scope_sequence>=0),
 PRIMARY KEY(owner_id,namespace),
 FOREIGN KEY(owner_id,namespace) REFERENCES dormant_timers(owner_id,namespace)
);

-- Older terminal Stops have no sequence. Require a new message after upgrade.
INSERT INTO agent_timer_terminal_cuts
 SELECT t.owner_id,t.namespace,c.sequence FROM dormant_timers t
 JOIN dormant_timer_targets g ON g.owner_id=t.owner_id AND g.namespace=t.namespace
 JOIN conversations c ON c.owner_id=g.owner_id AND c.id=g.conversation_id
 WHERE t.state='stopped';
