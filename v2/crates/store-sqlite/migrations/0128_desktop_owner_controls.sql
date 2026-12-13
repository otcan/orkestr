-- An owner takeover is stronger than a chat's ordinary sign-in handoff.
-- The corresponding owner_handoff continues to fence all existing lease paths.
CREATE TABLE desktop_owner_controls (
 owner_id TEXT NOT NULL,
 desktop_slug TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 control_id TEXT NOT NULL UNIQUE,
 mode TEXT NOT NULL CHECK(mode IN ('owner','stopped')),
 binding_revision INTEGER NOT NULL,
 grant_generation INTEGER NOT NULL,
 since_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,desktop_slug),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
