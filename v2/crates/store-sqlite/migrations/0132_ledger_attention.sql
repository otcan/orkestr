-- Communication state belongs to the existing exact request revision.
-- Silence changes neither the request state nor its authorization.
ALTER TABLE ledger_work_attention ADD COLUMN dormant_ms INTEGER;
ALTER TABLE ledger_work_attention ADD COLUMN resurfaced_ms INTEGER;
ALTER TABLE ledger_work_attention ADD COLUMN resurface_basis TEXT
 CHECK(resurface_basis IS NULL OR json_valid(resurface_basis));
