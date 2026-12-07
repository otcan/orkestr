-- Opt-in "stay signed in" browser devices (app lane A2). A device groups the
-- browser sessions of one remembered sign-in; revoking it ends them. Sessions
-- without a device keep their fixed lifetime and are untouched. auth_sessions
-- itself is unchanged: the link lives in its own table, so this migration is
-- undone by dropping the two new tables. Additive only (CREATE TABLE and
-- CREATE INDEX, no data rewrite).
CREATE TABLE browser_devices (
 id TEXT PRIMARY KEY,
 owner_id TEXT NOT NULL REFERENCES owners(id),
 label TEXT NOT NULL CHECK(length(label) BETWEEN 1 AND 64),
 created_at INTEGER NOT NULL,
 last_seen_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL,
 hard_expires_at INTEGER NOT NULL CHECK(hard_expires_at >= expires_at),
 revoked_at INTEGER
);
CREATE INDEX browser_devices_owner ON browser_devices(owner_id);
CREATE TABLE browser_device_sessions (
 token_hash TEXT PRIMARY KEY REFERENCES auth_sessions(token_hash) ON DELETE CASCADE,
 device_id TEXT NOT NULL REFERENCES browser_devices(id)
);
CREATE INDEX browser_device_sessions_device ON browser_device_sessions(device_id);
