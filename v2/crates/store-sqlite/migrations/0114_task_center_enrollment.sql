-- Optional enrollment policy and owner-scoped batch receipts.
-- See ROLLBACK_0116_CHECK and ROLLBACK_0116_DDL for the guarded inverse.
CREATE TABLE ledger_enrollment_policy (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 opted_out INTEGER NOT NULL CHECK(opted_out IN (0,1)),
 source TEXT CHECK(source IN ('manual','import') OR
     (substr(source,1,5)='wave:' AND length(source)>5 AND substr(source,6) NOT GLOB '*[^0-9]*')),
 footer_mode TEXT NOT NULL CHECK(footer_mode IN ('compact','off')),
 caps_zero INTEGER NOT NULL CHECK(caps_zero IN (0,1)),
 binding_floor INTEGER NOT NULL CHECK(binding_floor>=0),
 updated_ms INTEGER NOT NULL,
 revision TEXT NOT NULL,
 PRIMARY KEY(owner_id,conversation_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);

CREATE TABLE ledger_enrollment_batches (
 owner_id TEXT NOT NULL REFERENCES owners(id),
 batch_id TEXT NOT NULL,
 source TEXT NOT NULL,
 token_hash TEXT NOT NULL CHECK(length(token_hash)=64),
 snapshots TEXT NOT NULL CHECK(json_valid(snapshots)),
 applied_ms INTEGER NOT NULL,
 undone_ms INTEGER,
 PRIMARY KEY(owner_id,batch_id)
);
