-- The existing table's immutability trigger also covers this column.
-- Historical admissions have no intake-surface evidence.
ALTER TABLE message_request_sources ADD COLUMN owner_input_source TEXT
 CHECK(owner_input_source IN ('web_composer','whatsapp_adapter'));
