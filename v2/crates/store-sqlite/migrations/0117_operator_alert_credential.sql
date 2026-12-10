-- Keep 0112's coordinator CHECKs and values intact. The original conversation
-- scope CHECK follows the column rename and continues to enforce its scope.
ALTER TABLE service_credentials RENAME COLUMN purpose TO coordinator_purpose;
ALTER TABLE service_credentials ADD COLUMN alerts_purpose TEXT CHECK(
 alerts_purpose IS NULL OR (alerts_purpose='alerts' AND coordinator_purpose IS NULL AND conversation_scope IS NULL)
);
ALTER TABLE service_credentials ADD COLUMN purpose TEXT
 GENERATED ALWAYS AS (coalesce(coordinator_purpose, alerts_purpose)) VIRTUAL;
