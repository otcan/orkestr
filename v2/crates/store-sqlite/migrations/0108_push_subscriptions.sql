-- Web Push subscriptions (app lane A3), one per remembered browser device.
-- Pushes carry no payload; the endpoint URL is a capability of the browser's
-- push service and is never listed or logged. Additive only (CREATE TABLE).
CREATE TABLE push_subscriptions (
 device_id TEXT PRIMARY KEY REFERENCES browser_devices(id) ON DELETE CASCADE,
 -- Random per stored or changed subscription: a delivery outcome applies only
 -- to the generation it was sent to (never a clock value).
 generation TEXT NOT NULL UNIQUE CHECK(length(generation) = 32),
 endpoint TEXT NOT NULL CHECK(length(endpoint) BETWEEN 1 AND 2048),
 p256dh TEXT NOT NULL CHECK(length(p256dh) BETWEEN 1 AND 256),
 auth TEXT NOT NULL CHECK(length(auth) BETWEEN 1 AND 64),
 created_at INTEGER NOT NULL,
 last_ok_at INTEGER,
 last_error TEXT CHECK(last_error IS NULL OR length(last_error) <= 64)
);
