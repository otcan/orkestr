-- Migration 0135 retains a closed model-rejection class without keeping provider error text.
ALTER TABLE production_failure_classes RENAME TO production_failure_classes_previous;
CREATE TABLE production_failure_classes (
 event_id TEXT PRIMARY KEY REFERENCES production_observations(event_id),
 run_id TEXT NOT NULL REFERENCES production_runs(id),
 class TEXT NOT NULL CHECK(class IN ('authentication','quota','billing','provider','unknown','policy','model_unavailable'))
);
INSERT INTO production_failure_classes(rowid,event_id,run_id,class)
 SELECT rowid,event_id,run_id,class FROM production_failure_classes_previous;
DROP TABLE production_failure_classes_previous;
CREATE INDEX production_failure_classes_run ON production_failure_classes(run_id);
