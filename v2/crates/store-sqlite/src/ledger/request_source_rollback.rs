//! Guarded inverse for request provenance and truthful agent posts.
pub const ROLLBACK_0123_SHA384: &str = "429241880bbf3ba4c9128e6c230540407eef247592203dc8c54c2529b730ba9d58ebe62940a58911eaf9d548c9ed0113";
pub const ROLLBACK_0123_CHECK: &str = "SELECT
 (SELECT count(*) FROM ledger_request_sources)
 +(SELECT count(*) FROM conversation_posts WHERE author='agent')
 +(SELECT count(*) FROM ledger_events WHERE event='request.source_attached')
 +(SELECT count(*) FROM ledger_command_receipts WHERE kind IN ('request.publish','request.attach_source'))";
/// Execute only after the checksum and zero-use guard pass in the same writer.
pub const ROLLBACK_0123_DDL: &str = include_str!("request_source_down.sql");

#[cfg(test)]
pub(crate) async fn downgrade_request_sources(c: &mut sqlx::SqliteConnection) {
    use sha2::{Digest, Sha384};
    let (checksum, success): (Vec<u8>, bool) =
        sqlx::query_as("SELECT checksum,success FROM _sqlx_migrations WHERE version=123")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert!(success);
    let expected = Sha384::digest(include_bytes!(
        "../../migrations/0123_ledger_request_sources.sql"
    ));
    assert_eq!(format!("{expected:x}"), ROLLBACK_0123_SHA384);
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let used: i64 = sqlx::query_scalar(ROLLBACK_0123_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(
        used, 0,
        "request provenance or agent posts require a forward repair"
    );
    sqlx::raw_sql(ROLLBACK_0123_DDL)
        .execute(&mut *c)
        .await
        .unwrap();
    let removed =
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version=123 AND checksum=? AND success=1")
            .bind(checksum)
            .execute(c)
            .await
            .unwrap();
    assert_eq!(removed.rows_affected(), 1);
}
