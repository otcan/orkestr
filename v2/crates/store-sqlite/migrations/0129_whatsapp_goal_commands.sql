-- Historical goal events retain unknown channel provenance.
ALTER TABLE ledger_goal_events ADD COLUMN channel TEXT
 CHECK(channel IN ('web','whatsapp','agent','system','coordinator'));

-- Freeze the receipt before the current goal priorities can change again.
CREATE TABLE ledger_whatsapp_goal_receipts (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 source_message_id TEXT NOT NULL CHECK(length(source_message_id)=36),
 command_id TEXT NOT NULL CHECK(length(command_id) BETWEEN 1 AND 128),
 digest TEXT NOT NULL CHECK(length(digest)=64),
 receipt TEXT NOT NULL CHECK(json_valid(receipt)),
 PRIMARY KEY(owner_id,command_id),
 UNIQUE(owner_id,source_message_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
CREATE TRIGGER ledger_whatsapp_goal_receipts_fixed BEFORE UPDATE ON ledger_whatsapp_goal_receipts
BEGIN SELECT RAISE(ABORT,'WhatsApp goal receipt is immutable'); END;
