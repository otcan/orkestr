//! DDL-only inverse for the steering offset bound. Production rollback belongs
//! to the protected release operator, with all checks in one transaction.
pub const ROLLBACK_0126_SHA384: &str = "3e9b2998c8c6841864856038c229739b71698c5c48c9b23385ffb77c77b9a329fdf7dfe767e62f80fde69615a9e8a314";
pub const ROLLBACK_0126_CHECK: &str =
    "SELECT count(*) FROM production_steering WHERE written_bytes>65536";
/// Copy every row and rowid before replacing the table. The restored CHECK also
/// refuses any oversized row if a caller skipped the preflight.
pub const ROLLBACK_0126_DDL: &str = include_str!("steering_context_down.sql");

/// Historical fixtures call this before undoing migration 0125. The caller owns
/// the surrounding transaction; this helper does not exist in production.
#[cfg(test)]
pub(crate) async fn downgrade_steering_context_limit(c: &mut sqlx::SqliteConnection) {
    use sha2::{Digest, Sha384};
    let (checksum, success): (Vec<u8>, bool) =
        sqlx::query_as("SELECT checksum,success FROM _sqlx_migrations WHERE version=126")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert!(success);
    let expected = Sha384::digest(include_bytes!(
        "../migrations/0126_steering_context_bound.sql"
    ));
    assert_eq!(format!("{expected:x}"), ROLLBACK_0126_SHA384);
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let latest: i64 =
        sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success=1")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert_eq!(latest, 126, "undo later migrations first");
    let oversized: i64 = sqlx::query_scalar(ROLLBACK_0126_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(oversized, 0, "steering offsets require a forward repair");
    sqlx::raw_sql(ROLLBACK_0126_DDL).execute(c).await.unwrap();
}

#[cfg(test)]
mod tests;
