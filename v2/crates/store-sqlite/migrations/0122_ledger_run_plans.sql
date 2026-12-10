-- Latest-only provider metadata. No task link, event or reply is created.
CREATE TABLE ledger_run_plans (
 owner_id TEXT NOT NULL,
 run_id TEXT NOT NULL REFERENCES production_runs(id),
 conversation_id TEXT NOT NULL,
 provider TEXT NOT NULL CHECK(provider IN ('codex','claude')),
 items TEXT NOT NULL CHECK(
   length(CAST(items AS BLOB)) <= 8192
   AND json_valid(items) AND json_type(items) = 'array'
   AND json_array_length(items) <= 32
 ),
 updated_ms INTEGER NOT NULL,
 source_seq INTEGER NOT NULL CHECK(source_seq > 0),
 PRIMARY KEY(owner_id,run_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
