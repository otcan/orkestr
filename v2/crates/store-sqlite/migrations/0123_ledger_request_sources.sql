-- Preserve rowids, ordering, payloads and delivery receipts while giving
-- agent-created questions their own truthful author. No foreign keys point
-- to conversation_posts; this is the same table with one added author kind.
ALTER TABLE conversation_posts RENAME TO conversation_posts_before_request_sources;
DROP INDEX conversation_posts_pending;
DROP INDEX conversation_posts_recent;
DROP TRIGGER conversation_posts_fixed;
CREATE TABLE conversation_posts (
 id TEXT PRIMARY KEY CHECK(length(id)=36),
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 request_key TEXT NOT NULL CHECK(length(request_key) BETWEEN 1 AND 128),
 author TEXT NOT NULL CHECK(author IN ('coordinator','operator','agent')),
 label TEXT NOT NULL CHECK(length(label) BETWEEN 1 AND 40),
 provider TEXT CHECK(provider IS NULL OR length(provider) BETWEEN 1 AND 64),
 model TEXT CHECK(model IS NULL OR length(model) BETWEEN 1 AND 64),
 text TEXT NOT NULL CHECK(length(CAST(text AS BLOB)) BETWEEN 1 AND 16000),
 after_sequence INTEGER NOT NULL CHECK(after_sequence>=0),
 created_ms INTEGER NOT NULL,
 delivered_ms INTEGER,
 reasoning_effort TEXT,
 include_needs_you_footer INTEGER CHECK(include_needs_you_footer IS NULL OR (include_needs_you_footer=1 AND author='coordinator')),
 UNIQUE(owner_id,conversation_id,request_key),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
INSERT INTO conversation_posts(rowid,id,owner_id,conversation_id,request_key,author,label,provider,model,text,after_sequence,created_ms,delivered_ms,reasoning_effort,include_needs_you_footer)
 SELECT rowid,id,owner_id,conversation_id,request_key,author,label,provider,model,text,after_sequence,created_ms,delivered_ms,reasoning_effort,include_needs_you_footer FROM conversation_posts_before_request_sources;
DROP TABLE conversation_posts_before_request_sources;
CREATE INDEX conversation_posts_pending ON conversation_posts(owner_id,conversation_id,delivered_ms,created_ms);
CREATE INDEX conversation_posts_recent ON conversation_posts(owner_id,conversation_id,created_ms);
CREATE TRIGGER conversation_posts_fixed BEFORE UPDATE ON conversation_posts
 WHEN NEW.id<>OLD.id OR NEW.owner_id<>OLD.owner_id OR NEW.conversation_id<>OLD.conversation_id
  OR NEW.request_key<>OLD.request_key OR NEW.author<>OLD.author OR NEW.label<>OLD.label
  OR NEW.provider IS NOT OLD.provider OR NEW.model IS NOT OLD.model OR NEW.text<>OLD.text
  OR NEW.after_sequence<>OLD.after_sequence OR NEW.created_ms<>OLD.created_ms
  OR (OLD.delivered_ms IS NOT NULL AND NEW.delivered_ms IS NOT OLD.delivered_ms)
BEGIN SELECT RAISE(ABORT,'conversation post identity is fixed'); END;

-- Immutable per-revision question provenance. Source text stays in the normal
-- conversation stores; reading a card never publishes, answers or schedules.
CREATE TABLE ledger_request_sources (
 request_id TEXT NOT NULL,
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 request_revision INTEGER NOT NULL CHECK(request_revision>0),
 source_kind TEXT NOT NULL CHECK(source_kind IN ('post','result','update')),
 source_id TEXT NOT NULL CHECK(length(source_id)=36),
 text_sha256 TEXT NOT NULL CHECK(length(text_sha256)=64),
 created_ms INTEGER NOT NULL,
 PRIMARY KEY(request_id,request_revision),
 FOREIGN KEY(request_id,owner_id) REFERENCES ledger_requests(id,owner_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
CREATE INDEX ledger_request_sources_conversation
 ON ledger_request_sources(owner_id,conversation_id,source_kind,source_id);
CREATE TRIGGER ledger_request_sources_fixed BEFORE UPDATE ON ledger_request_sources
BEGIN SELECT RAISE(ABORT,'request source is immutable'); END;
CREATE TRIGGER ledger_request_sources_kept BEFORE DELETE ON ledger_request_sources
BEGIN SELECT RAISE(ABORT,'request source is kept'); END;
