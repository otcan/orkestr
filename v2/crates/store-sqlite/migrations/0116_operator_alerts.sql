-- Each source/name is one untrusted, owner-scoped alert group.
CREATE TABLE operator_alerts (
 id TEXT PRIMARY KEY NOT NULL,
 owner_id TEXT NOT NULL REFERENCES owners(id) ON DELETE CASCADE,
 source TEXT NOT NULL,
 name TEXT NOT NULL,
 severity TEXT NOT NULL CHECK(severity IN ('info','warn','crit','ok')),
 state TEXT NOT NULL CHECK(state IN ('firing','resolved')),
 action_item INTEGER NOT NULL CHECK(action_item IN (0,1)),
 case_id TEXT,
 title TEXT NOT NULL,
 what TEXT,
 impact TEXT,
 action TEXT,
 link TEXT,
 first_seen INTEGER NOT NULL,
 last_seen INTEGER NOT NULL,
 count INTEGER NOT NULL CHECK(count > 0),
 resolved_at INTEGER,
 updated_ms INTEGER NOT NULL,
 UNIQUE(owner_id, source, name),
 CHECK((state='resolved') = (severity='ok') AND (state='resolved') = (resolved_at IS NOT NULL))
);
CREATE INDEX operator_alerts_listing ON operator_alerts(owner_id, state, last_seen DESC, id);

-- Receipt keys outlive the displayed rows so old delivery retries cannot recreate them.
CREATE TABLE operator_alert_receipts (
 owner_id TEXT NOT NULL REFERENCES owners(id) ON DELETE CASCADE,
 event_key BLOB NOT NULL,
 received_ms INTEGER NOT NULL,
 PRIMARY KEY (owner_id, event_key)
) WITHOUT ROWID;
CREATE INDEX operator_alert_receipts_rate ON operator_alert_receipts(owner_id, received_ms);
