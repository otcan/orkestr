//! Guarded inverse for a deployment that has recorded no model rejections.
//! The release operator verifies the migration and runs the check and inverse
//! in a single immediate transaction.
pub const ROLLBACK_0135_SHA384: &str = "edf70a8d885fb68bdadffd1e35b443aec58d01ad1401727a07666281c86936d1636ffc554d3b46057c5c96a0491e04dc";
pub const ROLLBACK_0135_CHECK: &str =
    "SELECT count(*) FROM production_failure_classes WHERE class='model_unavailable'";
pub const ROLLBACK_0135_DDL: &str = "ALTER TABLE production_failure_classes RENAME TO production_failure_classes_after_135;
CREATE TABLE production_failure_classes (
 event_id TEXT PRIMARY KEY REFERENCES production_observations(event_id),
 run_id TEXT NOT NULL REFERENCES production_runs(id),
 class TEXT NOT NULL CHECK(class IN ('authentication','quota','billing','provider','unknown','policy'))
);
INSERT INTO production_failure_classes(rowid,event_id,run_id,class)
 SELECT rowid,event_id,run_id,class FROM production_failure_classes_after_135;
DROP TABLE production_failure_classes_after_135;
DELETE FROM _sqlx_migrations WHERE version=135;";

#[cfg(test)]
pub(crate) async fn downgrade(c: &mut sqlx::SqliteConnection) {
    use sha2::{Digest, Sha384};

    let (version, checksum): (i64, Vec<u8>) = sqlx::query_as(
        "SELECT version,checksum FROM _sqlx_migrations WHERE success=1 ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&mut *c)
    .await
    .unwrap();
    let expected = Sha384::digest(include_bytes!("../migrations/0135_model_unavailable.sql"));
    assert_eq!(version, 135, "undo later migrations first");
    assert_eq!(format!("{expected:x}"), ROLLBACK_0135_SHA384);
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let used: i64 = sqlx::query_scalar(ROLLBACK_0135_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(used, 0, "historical fixture must preserve model rejections");
    sqlx::raw_sql(ROLLBACK_0135_DDL).execute(c).await.unwrap();
}
