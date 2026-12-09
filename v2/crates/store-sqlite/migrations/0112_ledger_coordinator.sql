-- Nullable additions leave existing credentials, requests, events and posts unchanged.
-- See ROLLBACK_0112_CHECK and ROLLBACK_0112_DDL for the guarded down-step.
ALTER TABLE service_credentials ADD COLUMN purpose TEXT CHECK(purpose IS NULL OR purpose='coordinator');
ALTER TABLE service_credentials ADD COLUMN conversation_scope TEXT
 CHECK((purpose IS NULL AND conversation_scope IS NULL) OR
       (purpose IS 'coordinator' AND conversation_scope IS NOT NULL AND length(conversation_scope)=36));
ALTER TABLE ledger_requests ADD COLUMN asked_by_coordinator INTEGER CHECK(asked_by_coordinator IS NULL OR asked_by_coordinator=1);
-- Existing actor and channel CHECKs are retained. The marker qualifies system writes
-- as coordinator writes when the event is read.
ALTER TABLE ledger_events ADD COLUMN coordinator_actor INTEGER CHECK(coordinator_actor IS NULL OR (coordinator_actor=1 AND actor='system' AND channel='system'));
ALTER TABLE conversation_posts ADD COLUMN include_needs_you_footer INTEGER
 CHECK(include_needs_you_footer IS NULL OR (include_needs_you_footer=1 AND author='coordinator'));
CREATE INDEX ledger_coordinator_open_rate ON ledger_command_receipts(owner_id,scope,created_ms)
 WHERE kind='request.open' AND scope GLOB 'coordinator:*';
