use super::*;
use sha2::{Digest, Sha384};
use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};

const UP: &str = include_str!("../../migrations/0126_steering_context_bound.sql");
type ForeignKeyRow = (i64, i64, String, String, String, String, String, String);

async fn fixture() -> SqliteConnection {
    let mut c = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .in_memory(true)
            .foreign_keys(true),
    )
    .await
    .unwrap();
    for table in [
        "owners",
        "conversations",
        "production_runs",
        "messages",
        "events",
    ] {
        sqlx::raw_sql(&format!("CREATE TABLE {table}(id TEXT PRIMARY KEY)"))
            .execute(&mut c)
            .await
            .unwrap();
    }
    sqlx::raw_sql(
        "CREATE TABLE _sqlx_migrations(version INTEGER PRIMARY KEY,checksum BLOB NOT NULL,success INTEGER NOT NULL);
         INSERT INTO _sqlx_migrations VALUES(34,X'34',1);
         INSERT INTO owners VALUES('owner'); INSERT INTO conversations VALUES('thread');",
    )
    .execute(&mut c)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/0034_production_steering.sql"
    ))
    .execute(&mut c)
    .await
    .unwrap();
    for (rowid, state, grant, delivery, written) in [
        (-7, "queued", None, None, 0),
        (11, "reserved", Some("grant"), None, 0),
        (101, "delivery_unknown", None, Some("delivery"), 65536),
        (410, "acknowledged", None, Some("ack"), 42),
        (911, "rejected", None, Some("rejected"), 1),
    ] {
        for table in ["production_runs", "messages", "events"] {
            sqlx::query(&format!("INSERT INTO {table}(id) VALUES(?)"))
                .bind(state)
                .execute(&mut c)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO production_steering(rowid,id,owner_id,conversation_id,run_id,request_key,semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,disposition,state,grant_hash,delivery_hash,written_bytes) VALUES(?,?,'owner','thread',?,?,'digest','browser',?,?,1,'reserved',?,?,?,?)")
            .bind(rowid).bind(state).bind(state).bind(state).bind(state).bind(state)
            .bind(state).bind(grant).bind(delivery).bind(written).execute(&mut c).await.unwrap();
    }
    sqlx::query("INSERT INTO production_steering_turns VALUES('reserved','native-turn')")
        .execute(&mut c)
        .await
        .unwrap();
    c
}

async fn rows(c: &mut SqliteConnection) -> Vec<String> {
    sqlx::query_scalar("SELECT json_array(rowid,id,owner_id,conversation_id,run_id,request_key,semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,disposition,state,grant_hash,delivery_hash,written_bytes) FROM production_steering ORDER BY rowid")
        .fetch_all(c).await.unwrap()
}

async fn indexes(c: &mut SqliteConnection) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT name,sql FROM sqlite_schema WHERE type='index' AND tbl_name='production_steering' ORDER BY name")
        .fetch_all(c).await.unwrap()
}

async fn schema(c: &mut SqliteConnection) -> String {
    sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE name='production_steering'")
        .fetch_one(c)
        .await
        .unwrap()
}

#[tokio::test]
async fn steering_context_bound_round_trip_preserves_rows_and_constraints() {
    let mut c = fixture().await;
    let before = rows(&mut c).await;
    let before_indexes = indexes(&mut c).await;
    let before_schema = schema(&mut c).await;
    let before_fks: Vec<ForeignKeyRow> =
        sqlx::query_as("PRAGMA foreign_key_list(production_steering)")
            .fetch_all(&mut c)
            .await
            .unwrap();
    sqlx::raw_sql(UP).execute(&mut c).await.unwrap();
    let digest = Sha384::digest(UP.as_bytes());
    assert_eq!(format!("{digest:x}"), ROLLBACK_0126_SHA384);
    sqlx::query("INSERT INTO _sqlx_migrations VALUES(126,?,1)")
        .bind(digest.as_slice())
        .execute(&mut c)
        .await
        .unwrap();
    assert_eq!(rows(&mut c).await, before);
    assert_eq!(indexes(&mut c).await, before_indexes);
    assert_eq!(
        schema(&mut c).await,
        before_schema
            .replacen("production_steering (", "\"production_steering\" (", 1)
            .replacen("65536", "98305", 1)
    );
    let after_fks: Vec<ForeignKeyRow> =
        sqlx::query_as("PRAGMA foreign_key_list(production_steering)")
            .fetch_all(&mut c)
            .await
            .unwrap();
    assert_eq!(after_fks, before_fks);
    for assignments in [
        "written_bytes=-1",
        "written_bytes=98306",
        "scope_sequence=0",
        "disposition='unknown'",
        "state='unknown'",
        "grant_hash='forged'",
        "delivery_hash='forged'",
        "owner_id='missing'",
        "request_key='reserved'",
        "message_id='reserved'",
        "event_id='reserved'",
    ] {
        assert!(
            sqlx::query(&format!(
                "UPDATE production_steering SET {assignments} WHERE id='queued'"
            ))
            .execute(&mut c)
            .await
            .is_err(),
            "{assignments}"
        );
    }
    assert!(
        sqlx::query("UPDATE production_steering SET run_id='reserved' WHERE id='delivery_unknown'")
            .execute(&mut c)
            .await
            .is_err(),
        "one pending steering per run"
    );
    sqlx::query("UPDATE production_steering SET written_bytes=98305 WHERE rowid=101")
        .execute(&mut c)
        .await
        .unwrap();
    let oversized: i64 = sqlx::query_scalar(ROLLBACK_0126_CHECK)
        .fetch_one(&mut c)
        .await
        .unwrap();
    assert_eq!(oversized, 1);
    let large_rows = rows(&mut c).await;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut c)
        .await
        .unwrap();
    assert!(sqlx::raw_sql(ROLLBACK_0126_DDL)
        .execute(&mut c)
        .await
        .is_err());
    sqlx::query("ROLLBACK").execute(&mut c).await.unwrap();
    assert_eq!(
        rows(&mut c).await,
        large_rows,
        "refusal keeps the larger offset"
    );
    sqlx::query("UPDATE production_steering SET written_bytes=65536 WHERE rowid=101")
        .execute(&mut c)
        .await
        .unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut c)
        .await
        .unwrap();
    downgrade_steering_context_limit(&mut c).await;
    sqlx::query("COMMIT").execute(&mut c).await.unwrap();
    assert_eq!(rows(&mut c).await, before);
    assert_eq!(indexes(&mut c).await, before_indexes);
    assert_eq!(
        schema(&mut c).await,
        before_schema,
        "historical preflight requires exact raw sqlite_schema SQL"
    );
    assert!(
        sqlx::query("UPDATE production_steering SET written_bytes=65537 WHERE rowid=101")
            .execute(&mut c)
            .await
            .is_err()
    );
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&mut c)
        .await
        .unwrap()
        .is_empty());
    let native: String = sqlx::query_scalar("SELECT native_turn_id FROM production_steering_turns")
        .fetch_one(&mut c)
        .await
        .unwrap();
    assert_eq!(native, "native-turn");
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut c)
            .await
            .unwrap();
    assert_eq!(versions, vec![34]);
}
