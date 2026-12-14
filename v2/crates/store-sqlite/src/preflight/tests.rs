use super::*;
use crate::Store;
use std::collections::BTreeMap;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let root = PathBuf::from(std::env::var_os("ORKESTR_V2_HOME").expect("isolated test home"))
            .join(format!("preflight-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root.canonicalize().unwrap())
    }
    fn db(&self) -> PathBuf {
        self.0.join("test.sqlite3")
    }
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                assert!(
                    entry.file_type().unwrap().is_file(),
                    "scratch directory leaked"
                );
                (entry.file_name().into(), fs::read(entry.path()).unwrap())
            })
            .collect()
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
async fn raw(path: &Path) -> SqliteConnection {
    SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true),
    )
    .await
    .unwrap()
}
async fn refused_unchanged(dir: &Directory) {
    let before = dir.files();
    assert!(open_and_expect_one_attempt(&dir.db()).await.is_err());
    assert_eq!(dir.files(), before, "refusal changed database/sidecars");
}

async fn open_and_expect_one_attempt(path: &Path) -> crate::Result<Store> {
    let mut attempts = 0;
    let result = Store::open_with_attempt_hook(path, || attempts += 1).await;
    assert_eq!(attempts, 1, "a permanent refusal must use one open attempt");
    result
}

#[tokio::test]
async fn existing_empty_foreign_and_orphan_sidecars_are_preserved() {
    for setup in [
        "",
        "CREATE TABLE foreign_data(value TEXT); INSERT INTO foreign_data VALUES ('synthetic');",
    ] {
        let dir = Directory::new();
        let mut conn = raw(&dir.db()).await;
        if !setup.is_empty() {
            sqlx::raw_sql(setup).execute(&mut conn).await.unwrap();
        }
        conn.close().await.unwrap();
        refused_unchanged(&dir).await;
    }
    let dir = Directory::new();
    fs::write(dir.db(), []).unwrap();
    refused_unchanged(&dir).await;
    for suffix in ["-wal", "-shm", "-journal"] {
        let dir = Directory::new();
        fs::write(sidecar(&dir.db(), suffix), b"synthetic orphan").unwrap();
        refused_unchanged(&dir).await;
    }
}

#[tokio::test]
async fn future_changed_checksum_and_altered_schema_are_preserved() {
    for sql in [
        "INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES (999,'future',1,X'00',0)",
        "UPDATE _sqlx_migrations SET checksum=X'00' WHERE version=1",
        "ALTER TABLE messages ADD COLUMN unexpected TEXT",
        "CREATE TRIGGER unexpected AFTER INSERT ON owners BEGIN SELECT 1; END",
    ] {
        let dir = Directory::new();
        let store = Store::open(&dir.db()).await.unwrap();
        store.close().await;
        let mut conn = raw(&dir.db()).await;
        sqlx::raw_sql(sql).execute(&mut conn).await.unwrap();
        conn.close().await.unwrap();
        refused_unchanged(&dir).await;
    }
}

#[tokio::test]
async fn newer_schema_is_reported_after_refusal_without_source_writes() {
    let known = sqlx::migrate!("./migrations").iter().count();
    let dir = Directory::new();
    let store = Store::open(&dir.db()).await.unwrap();
    store.close().await;
    assert_eq!(
        Store::newer_schema(&dir.db()).await,
        None,
        "current schema is not newer"
    );
    let mut conn = raw(&dir.db()).await;
    for version in [9998, 9999] {
        sqlx::query("INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES (?,'future',1,X'00',0)")
            .bind(version)
            .execute(&mut conn)
            .await
            .unwrap();
    }
    conn.close().await.unwrap();
    refused_unchanged(&dir).await;
    let before = dir.files();
    assert_eq!(
        Store::newer_schema(&dir.db()).await,
        Some((known + 2, known))
    );
    assert_eq!(dir.files(), before, "probe changed database/sidecars");
    assert_eq!(
        Store::newer_schema(&dir.0.join("missing.sqlite3")).await,
        None
    );
    // Aliases and FIFOs are never followed or read (a FIFO copy would block).
    #[cfg(unix)]
    {
        let alias = dir.0.join("alias.sqlite3");
        std::os::unix::fs::symlink(dir.db(), &alias).unwrap();
        assert_eq!(Store::newer_schema(&alias).await, None);
        fs::remove_file(&alias).unwrap();
        let fifo = dir.0.join("fifo.sqlite3");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let probe = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            Store::newer_schema(&fifo),
        )
        .await;
        assert_eq!(probe.expect("FIFO probe must not block"), None);
        fs::remove_file(&fifo).unwrap();
    }
}

#[tokio::test]
async fn future_migration_only_in_live_wal_is_refused_without_source_writes() {
    let dir = Directory::new();
    let store = Store::open(&dir.db()).await.unwrap();
    store.close().await;
    let main_before = fs::read(dir.db()).unwrap();
    let mut conn = raw(&dir.db()).await;
    sqlx::query("PRAGMA wal_autocheckpoint=0")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES (999,'future',1,X'00',0)")
        .execute(&mut conn).await.unwrap();
    assert_eq!(
        fs::read(dir.db()).unwrap(),
        main_before,
        "future version must remain WAL-only"
    );
    assert!(fs::metadata(sidecar(&dir.db(), "-wal")).unwrap().len() > 32);
    refused_unchanged(&dir).await;
    conn.close().await.unwrap();
}

#[tokio::test]
async fn foreign_live_wal_is_refused_without_source_writes() {
    let dir = Directory::new();
    let mut conn = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(dir.db())
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
    )
    .await
    .unwrap();
    sqlx::query("PRAGMA wal_autocheckpoint=0")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE foreign_data(value TEXT); INSERT INTO foreign_data VALUES ('synthetic');",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    refused_unchanged(&dir).await;
    conn.close().await.unwrap();
}

#[tokio::test]
async fn supported_earlier_migration_prefix_is_identified_then_upgraded() {
    let dir = Directory::new();
    let mut conn = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(dir.db())
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
    )
    .await
    .unwrap();
    conn.ensure_migrations_table().await.unwrap();
    let migrator = sqlx::migrate!("./migrations");
    let first = migrator.iter().next().unwrap();
    sqlx::raw_sql(&first.sql).execute(&mut conn).await.unwrap();
    sqlx::query("INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES (?,?,1,?,0)")
        .bind(first.version).bind(first.description.as_ref()).bind(first.checksum.as_ref())
        .execute(&mut conn).await.unwrap();
    conn.close().await.unwrap();
    let before_recovery = dir.files();
    assert!(Store::open_current(&dir.db()).await.is_err());
    assert_eq!(
        before_recovery,
        dir.files(),
        "recovery must not upgrade an older Core"
    );
    let store = Store::open(&dir.db()).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(count as usize, migrator.iter().count());
    store.close().await;
    let reopened = Store::open(&dir.db()).await.unwrap();
    reopened.close().await;
}

#[tokio::test]
async fn current_only_open_never_initializes_and_preserves_current_schema() {
    let dir = Directory::new();
    assert!(Store::open_current(&dir.db()).await.is_err());
    assert!(dir.files().is_empty());
    let store = Store::open(&dir.db()).await.unwrap();
    store
        .setup("synthetic-owner", "synthetic-hash")
        .await
        .unwrap();
    let schema_query =
        "SELECT type,name,sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY type,name";
    let before_schema: Vec<(String, String, String)> = sqlx::query_as(schema_query)
        .fetch_all(&store.pool)
        .await
        .unwrap();
    let migrations_query = "SELECT version,description,success,checksum,execution_time FROM _sqlx_migrations ORDER BY version";
    let before_migrations: Vec<(i64, String, bool, Vec<u8>, i64)> =
        sqlx::query_as(migrations_query)
            .fetch_all(&store.pool)
            .await
            .unwrap();
    let before_owner = store.credentials("synthetic-owner").await.unwrap();
    store.close().await;
    // Retain this fixture's first diagnostic even when another parallel test
    // has recently emitted the same error class. Snapshot work inherits scope.
    let current = crate::store_diagnostics::Operation::PreflightCurrentOpen
        .scope(Store::open_current(&dir.db()))
        .await
        .unwrap();
    assert_eq!(
        current.credentials("synthetic-owner").await.unwrap(),
        before_owner
    );
    let after_schema: Vec<(String, String, String)> = sqlx::query_as(schema_query)
        .fetch_all(&current.pool)
        .await
        .unwrap();
    let after_migrations: Vec<(i64, String, bool, Vec<u8>, i64)> = sqlx::query_as(migrations_query)
        .fetch_all(&current.pool)
        .await
        .unwrap();
    assert_eq!(before_schema, after_schema);
    assert_eq!(before_migrations, after_migrations);
    current.close().await;
}

async fn populated_dispatch_prefix(dir: &Directory) -> SqliteConnection {
    let mut conn = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(dir.db())
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
    )
    .await
    .unwrap();
    conn.ensure_migrations_table().await.unwrap();
    let migrator = sqlx::migrate!("./migrations");
    for migration in migrator.iter().take(4) {
        conn.apply(migration).await.unwrap();
    }
    sqlx::raw_sql("INSERT INTO owners(id,username,password_hash) VALUES('owner','synthetic','synthetic');
    INSERT INTO conversations(id,owner_id,sequence) VALUES('conversation','owner',1);
    INSERT INTO messages VALUES('message','owner','conversation','input','digest','synthetic','owner',1);
    INSERT INTO events(id,owner_id,conversation_id,message_id,sequence) VALUES('event','owner','conversation','message',1);
    INSERT INTO outbox(event_id) VALUES('event');
    INSERT INTO fixture_supervisors VALUES('context','owner','synthetic','key','incarnation',1,9999999999999);
    INSERT INTO session_bindings(id,owner_id,conversation_id,role,provider_kind,provider_namespace,native_session_id,state) VALUES('session','owner','conversation','deep','explicit_fixture','synthetic','synthetic-native','busy');
    INSERT INTO fixture_readiness VALUES('session','context','incarnation',1);
    INSERT INTO fixture_runs VALUES('run','context','incarnation','owner','conversation','session','synthetic-native',1,'message','event',1,1,'run-key','digest',1,1,9999999999999,1,'starting','delivery_unknown',NULL,NULL,NULL);
    INSERT INTO reasoning_inbox(conversation_id,sequence,message_id,event_id,state,claimant_session_id,claim_generation,claim_deadline_ms,admitted_fixture_run_id) VALUES('conversation',1,'message','event','consumed','session',1,9999999999999,'run');").execute(&mut conn).await.unwrap();
    conn
}

#[tokio::test]
async fn populated_dispatch_prefix_upgrade_preserves_inbound_links_and_checksums() {
    let dir = Directory::new();
    let mut conn = populated_dispatch_prefix(&dir).await;
    let legacy: (String, String, i64, String) =
        sqlx::query_as("SELECT id,message_id,sequence,occurred_at FROM events")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    let checksums: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    conn.close().await.unwrap();
    let store = Store::open(&dir.db()).await.unwrap();
    let after: (String, String, i64, String) =
        sqlx::query_as("SELECT id,message_id,sequence,occurred_at FROM events")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(legacy, after);
    let after_checksums: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT checksum FROM _sqlx_migrations WHERE version<=4 ORDER BY version",
    )
    .fetch_all(&store.pool)
    .await
    .unwrap();
    assert_eq!(checksums, after_checksums);
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&store.pool)
        .await
        .unwrap()
        .is_empty());
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM reasoning_inbox i JOIN fixture_runs r ON r.id=i.admitted_fixture_run_id JOIN events e ON e.id=r.event_id JOIN outbox o ON o.event_id=e.id WHERE i.event_id=e.id AND r.message_id=e.message_id").fetch_one(&store.pool).await.unwrap();
    assert_eq!(links, 1);
    let issued: (String, i64, i64) =
        sqlx::query_as("SELECT run_id,generation,lease_deadline_ms FROM fixture_run_leases")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(issued, ("run".into(), 1, 9999999999999));
    store.close().await;
    Store::open(&dir.db()).await.unwrap().close().await;
}

#[tokio::test]
async fn data_constraint_upgrade_failure_in_live_wal_preserves_source_and_sidecars() {
    let dir = Directory::new();
    let mut conn = populated_dispatch_prefix(&dir).await;
    sqlx::raw_sql("PRAGMA wal_autocheckpoint=0;
    INSERT INTO fixture_runs SELECT 'run-two',context_id,incarnation_id,owner_id,conversation_id,session_id,native_session_id,binding_generation,message_id,event_id,scope_sequence+1,claim_generation,'run-key-two',input_digest,lease_generation,dispatch_fence,lease_deadline_ms,attempt,'blocked','quarantined',NULL,NULL,NULL FROM fixture_runs;").execute(&mut conn).await.unwrap();
    // Valid prefix 4 permits historical reuse; selected no-reuse migration cannot
    // silently discard this conflicting history. Its copy rehearsal must refuse.
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&mut conn)
        .await
        .unwrap()
        .is_empty());
    refused_unchanged(&dir).await;
    conn.close().await.unwrap();
}

#[tokio::test]
async fn populated_observation_prefix_upgrade_preserves_rows_and_issued_history() {
    let dir = Directory::new();
    let mut conn = populated_dispatch_prefix(&dir).await;
    for migration in sqlx::migrate!("./migrations").iter().skip(4).take(2) {
        conn.apply(migration).await.unwrap();
    }
    sqlx::raw_sql("INSERT INTO events(id,owner_id,conversation_id,sequence,kind,schema_version) VALUES('observed','owner','conversation',2,'fixture_provider_observed',2);
    INSERT INTO outbox(event_id) VALUES('observed');
    INSERT INTO fixture_observations VALUES('observed','run',1,'digest','started',NULL,1,1,'running');
    UPDATE fixture_runs SET state='running'; UPDATE conversations SET sequence=2;
    INSERT INTO fixture_run_leases VALUES('run',2,9999999999999);").execute(&mut conn).await.unwrap();
    let checksums: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    let before: Vec<(String, String, i64, String)> =
        sqlx::query_as("SELECT id,kind,sequence,occurred_at FROM events ORDER BY sequence")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    conn.close().await.unwrap();
    let store = Store::open(&dir.db()).await.unwrap();
    let after: Vec<(String, String, i64, String)> =
        sqlx::query_as("SELECT id,kind,sequence,occurred_at FROM events ORDER BY sequence")
            .fetch_all(&store.pool)
            .await
            .unwrap();
    assert_eq!(before, after);
    let after_checksums: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT checksum FROM _sqlx_migrations WHERE version<=6 ORDER BY version",
    )
    .fetch_all(&store.pool)
    .await
    .unwrap();
    assert_eq!(checksums, after_checksums);
    let issued: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT generation,purpose,dispatch_fence FROM fixture_run_leases ORDER BY generation",
    )
    .fetch_all(&store.pool)
    .await
    .unwrap();
    assert_eq!(
        issued,
        vec![(1, "execution".into(), 1), (2, "execution".into(), 1)]
    );
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM fixture_observations o JOIN events e ON e.id=o.event_id JOIN outbox b ON b.event_id=e.id JOIN fixture_runs r ON r.id=o.run_id JOIN reasoning_inbox i ON i.admitted_fixture_run_id=r.id WHERE o.kind='started' AND o.receipt_state='running' AND r.state='running' AND i.state='consumed'").fetch_one(&store.pool).await.unwrap();
    assert_eq!(links, 1);
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&store.pool)
        .await
        .unwrap()
        .is_empty());
    store.close().await;
    Store::open(&dir.db()).await.unwrap().close().await;
}

mod close;
mod schema36_edges;
mod startup;
mod upgrade;
