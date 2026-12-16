-- Idempotency receipts commit with the corresponding timer mutation and audit.
CREATE TABLE agent_timer_receipts (
 owner_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 operation TEXT NOT NULL,
 target_namespace TEXT NOT NULL,
 request_key TEXT NOT NULL,
 -- Creation replays also verify the original request body.
 request_digest TEXT CHECK(length(request_digest)=64),
 timer_view TEXT NOT NULL CHECK(json_valid(timer_view)),
 PRIMARY KEY(owner_id,conversation_id,operation,target_namespace,request_key),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
