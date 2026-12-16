//! Down-steps of the task ledger migrations. The
//! operator's rollback tool owns them; this crate never runs them.

/// Down-step of migration 0109 for the DDL-only rollback path (the operator's
/// rollback tool owns it; this crate never runs it). Run the check and the DDL
/// in one `BEGIN IMMEDIATE` transaction and refuse unless the check is 0: any
/// ledger row is owner work an older server could neither show nor keep.
pub const ROLLBACK_0109_CHECK: &str = "SELECT (SELECT count(*) FROM ledger_enrollments)+(SELECT count(*) FROM ledger_tasks)+(SELECT count(*) FROM ledger_requests)+(SELECT count(*) FROM ledger_responses)+(SELECT count(*) FROM ledger_task_runs)+(SELECT count(*) FROM ledger_continuations)+(SELECT count(*) FROM ledger_events)+(SELECT count(*) FROM ledger_command_receipts)+(SELECT count(*) FROM ledger_message_links)+(SELECT count(*) FROM ledger_binding_cursors)";
/// The DDL of the 0109 down-step; only after `ROLLBACK_0109_CHECK` returned 0.
/// Indexes and triggers go with their tables; referencing tables drop first.
pub const ROLLBACK_0109_DDL: &str = "DROP TABLE ledger_binding_cursors;
DROP TABLE ledger_message_links;
DROP TABLE ledger_command_receipts;
DROP TABLE ledger_events;
DROP TABLE ledger_continuations;
DROP TABLE ledger_task_runs;
DROP TABLE ledger_responses;
DROP TABLE ledger_requests;
DROP TABLE ledger_tasks;
DROP TABLE ledger_enrollments;
DELETE FROM _sqlx_migrations WHERE version=109;";

/// Down-step of migration 0110 (ORK-896), run before the 0109 one: the same
/// rule, one `BEGIN IMMEDIATE` transaction, refused unless the check is 0.
pub const ROLLBACK_0110_CHECK: &str = "SELECT (SELECT count(*) FROM ledger_dependencies)+(SELECT count(*) FROM ledger_system_continuations)+(SELECT count(*) FROM ledger_system_limits)";
/// The DDL of the 0110 down-step; only after `ROLLBACK_0110_CHECK` returned 0.
pub const ROLLBACK_0110_DDL: &str = "DROP TABLE ledger_system_limits;
DROP TABLE ledger_system_continuations;
DROP TABLE ledger_dependencies;
DELETE FROM _sqlx_migrations WHERE version=110;";

/// Down-step of migration 0111, before the earlier ledger down-steps. Keep
/// recorded owner intake provenance, so refuse unless the check is 0.
pub const ROLLBACK_0111_CHECK: &str =
    "SELECT count(*) FROM message_request_sources WHERE owner_input_source IS NOT NULL";
/// Run with the check in one `BEGIN IMMEDIATE` transaction.
pub const ROLLBACK_0111_DDL: &str =
    "ALTER TABLE message_request_sources DROP COLUMN owner_input_source;
DELETE FROM _sqlx_migrations WHERE version=111;";

/// Test inside the same BEGIN IMMEDIATE transaction as the down-step.
pub const ROLLBACK_0112_CHECK: &str = "SELECT
 (SELECT count(*) FROM service_credentials WHERE purpose IS NOT NULL OR conversation_scope IS NOT NULL)
 +(SELECT count(*) FROM ledger_requests WHERE asked_by_coordinator IS NOT NULL)
 +(SELECT count(*) FROM ledger_events WHERE coordinator_actor IS NOT NULL)
 +(SELECT count(*) FROM conversation_posts WHERE include_needs_you_footer IS NOT NULL)";
/// Refuse the down-step unless the check returned zero.
pub const ROLLBACK_0112_DDL: &str = "DROP INDEX ledger_coordinator_open_rate;
ALTER TABLE conversation_posts DROP COLUMN include_needs_you_footer;
ALTER TABLE ledger_events DROP COLUMN coordinator_actor;
ALTER TABLE ledger_requests DROP COLUMN asked_by_coordinator;
ALTER TABLE service_credentials DROP COLUMN conversation_scope;
ALTER TABLE service_credentials DROP COLUMN purpose;
DELETE FROM _sqlx_migrations WHERE version=112;";

/// Test in the same BEGIN IMMEDIATE transaction as the inverse.
pub const ROLLBACK_0114_CHECK: &str = "SELECT
 (SELECT count(*) FROM ledger_enrollment_policy)
 +(SELECT count(*) FROM ledger_enrollment_batches)";
/// Refuse the down-step unless the check returned zero.
pub const ROLLBACK_0114_DDL: &str = "DROP TABLE ledger_enrollment_batches;
DROP TABLE ledger_enrollment_policy;
DELETE FROM _sqlx_migrations WHERE version=114;";

/// Run the 0129, 0121 and 0120 down-steps first.
/// Test within the same BEGIN IMMEDIATE transaction as the 0115 down-step.
pub const ROLLBACK_0115_CHECK: &str = "SELECT
 (SELECT count(*) FROM _sqlx_migrations WHERE version IN (129,121,120))
 +(SELECT count(*) FROM ledger_goal_settings)
 +(SELECT count(*) FROM ledger_goals)
 +(SELECT count(*) FROM ledger_goal_proposals)
 +(SELECT count(*) FROM ledger_goal_events)
 +(SELECT count(*) FROM ledger_command_receipts WHERE kind IN ('goal.update','goal.propose','goal.event','goal.set'))";
/// Refuse the DDL-only down-step unless the check returned zero.
pub const ROLLBACK_0115_DDL: &str = "DROP TABLE ledger_goal_events;
DROP TABLE ledger_goal_proposals;
DROP TABLE ledger_goals;
DROP TABLE ledger_goal_settings;
DELETE FROM _sqlx_migrations WHERE version=115;";

/// Check the pinned version, checksum and expected schema inside the same
/// BEGIN IMMEDIATE transaction before running this zero-loss guard.
/// Apply this down-step before checking or running the 0115 down-step.
pub const ROLLBACK_0120_CHECK: &str = "SELECT
 (SELECT count(*) FROM ledger_work_fields)
 +(SELECT count(*) FROM ledger_evidence_refs)
 +(SELECT count(*) FROM ledger_progress_marks)
 +(SELECT count(*) FROM ledger_command_receipts WHERE kind IN
   ('work.fields.update','work.evidence.record','work.progress.record'))";
/// Refuse the DDL-only down-step unless the guard returned zero.
pub const ROLLBACK_0120_DDL: &str = "DROP TABLE ledger_progress_marks;
DROP TABLE ledger_evidence_refs;
DROP TABLE ledger_work_fields;
DROP INDEX ledger_goals_by_owner_id;
DELETE FROM _sqlx_migrations WHERE version=120;";

#[cfg(test)]
pub(crate) async fn downgrade_task_center_fields(tx: &mut super::Conn) {
    use sha2::{Digest, Sha384};

    let checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version=120 AND success=1")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(
        checksum,
        Sha384::digest(include_bytes!(
            "../../migrations/0120_task_center_fields.sql"
        ))
        .to_vec()
    );
    let schema: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE
          (type='table' AND name IN ('ledger_work_fields','ledger_evidence_refs','ledger_progress_marks'))
          OR (type='index' AND name='ledger_goals_by_owner_id')",
    ).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(
        schema, 4,
        "historical fixture must match the reviewed inverse"
    );
    let used: i64 = sqlx::query_scalar(ROLLBACK_0120_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        used, 0,
        "historical fixture must not erase Task Center fields"
    );
    sqlx::raw_sql(ROLLBACK_0120_DDL).execute(tx).await.unwrap();
}

/// Run this guard with the inverse in one BEGIN IMMEDIATE transaction.
/// Preserve used cursors and completion fences until explicitly reconciled.
pub const ROLLBACK_0125_CHECK: &str = "SELECT (SELECT count(*) FROM ledger_goal_recovery_cursors)+(SELECT count(*) FROM ledger_goal_completion_fences)";
pub const ROLLBACK_0125_DDL: &str = "DROP TABLE ledger_goal_recovery_cursors;
DROP TABLE ledger_goal_completion_fences;
DELETE FROM _sqlx_migrations WHERE version=125;";

#[cfg(test)]
pub(super) async fn downgrade_agent_timer_receipts(c: &mut super::Conn) {
    use sha2::{Digest, Sha384};

    let (version, checksum): (i64, Vec<u8>) = sqlx::query_as(
        "SELECT version,checksum FROM _sqlx_migrations WHERE success=1 ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&mut *c)
    .await
    .unwrap();
    let expected = Sha384::digest(include_bytes!(
        "../../migrations/0137_agent_timer_terminal_cuts.sql"
    ));
    assert_eq!(version, 137, "undo later migrations first");
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version=136 AND success=1")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert_eq!(
        checksum,
        Sha384::digest(include_bytes!(
            "../../migrations/0136_agent_timer_receipts.sql"
        ))
        .to_vec()
    );
    let used: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM agent_timer_receipts)
              + (SELECT count(*) FROM agent_timer_terminal_cuts)",
    )
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!(used, 0, "historical fixture must preserve timer receipts");
    sqlx::raw_sql(
        "DROP TABLE agent_timer_terminal_cuts;
         DROP TABLE agent_timer_receipts;
         DELETE FROM _sqlx_migrations WHERE version IN (136,137);",
    )
    .execute(c)
    .await
    .unwrap();
}

#[cfg(test)]
pub(crate) async fn downgrade_goal_recovery(c: &mut sqlx::SqliteConnection) {
    downgrade_agent_timer_receipts(c).await;
    crate::model_rejection_rollback::downgrade(c).await;
    downgrade_whatsapp_goals(c).await;
    downgrade_run_plans(c).await;
    downgrade_continuous_goals(c).await;
    crate::steering_rollback::downgrade_steering_context_limit(c).await;
    use sha2::{Digest, Sha384};
    let checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version=125 AND success=1")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert_eq!(
        checksum,
        Sha384::digest(include_bytes!(
            "../../migrations/0125_goal_completion_recovery.sql"
        ))
        .to_vec()
    );
    let used: i64 = sqlx::query_scalar(ROLLBACK_0125_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(
        used, 0,
        "historical fixture must preserve recovery cursors and Stop fences"
    );
    sqlx::raw_sql(ROLLBACK_0125_DDL).execute(c).await.unwrap();
}

/// Continuous goal policies and decisions are owner work. Check the pinned
/// migration and verify this returns zero inside the inverse transaction.
pub const ROLLBACK_0127_SHA384: &str = "d122dd00b4b6be3ad8234dafbe127443e1dd49f6dfb93543d1c307d292a606f3d812d9e03f82dd0c62acda9be9f0e7d2";
pub const ROLLBACK_0127_CHECK: &str = "SELECT
 (SELECT count(*) FROM ledger_continuous_goals)
 +(SELECT count(*) FROM ledger_goal_iterations)
 +(SELECT count(*) FROM ledger_command_receipts WHERE kind IN
 ('goal.continuous_policy','goal.iteration_result','goal.iteration_decide'))";
pub const ROLLBACK_0127_DDL: &str = "DROP TABLE ledger_goal_iterations;
DROP TABLE ledger_continuous_goals;
DELETE FROM _sqlx_migrations WHERE version=127;";

#[cfg(test)]
async fn downgrade_continuous_goals(c: &mut sqlx::SqliteConnection) {
    use sha2::{Digest, Sha384};
    let (version, checksum): (i64, Vec<u8>) = sqlx::query_as(
        "SELECT version,checksum FROM _sqlx_migrations WHERE success=1 ORDER BY version DESC LIMIT 1",
    ).fetch_one(&mut *c).await.unwrap();
    assert_eq!(version, 127, "undo later migrations first");
    let expected = Sha384::digest(include_bytes!("../../migrations/0127_continuous_goals.sql"));
    assert_eq!(format!("{expected:x}"), ROLLBACK_0127_SHA384);
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let used: i64 = sqlx::query_scalar(ROLLBACK_0127_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(
        used, 0,
        "historical fixture must preserve continuous goal records"
    );
    sqlx::raw_sql(ROLLBACK_0127_DDL).execute(c).await.unwrap();
}

/// Count disposable snapshots before the inverse, in the same transaction.
pub const ROLLBACK_0128_CHECK: &str = "SELECT count(*) FROM ledger_run_plans";
/// After verifying the applied migration checksum, discard derived snapshots
/// and remove the table in a single `BEGIN IMMEDIATE` transaction.
pub const ROLLBACK_0128_DDL: &str = "DELETE FROM ledger_run_plans;
DROP TABLE ledger_run_plans;
DELETE FROM _sqlx_migrations WHERE version=128;";

#[cfg(test)]
async fn downgrade_run_plans(c: &mut sqlx::SqliteConnection) {
    use sha2::{Digest, Sha384};
    let (version, checksum): (i64, Vec<u8>) = sqlx::query_as(
        "SELECT version,checksum FROM _sqlx_migrations WHERE success=1 ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!(version, 128, "undo later migrations first");
    let expected = Sha384::digest(include_bytes!("../../migrations/0128_ledger_run_plans.sql"));
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let rows: i64 = sqlx::query_scalar(ROLLBACK_0128_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(rows, 0, "historical fixture must not erase run plans");
    sqlx::raw_sql(ROLLBACK_0128_DDL).execute(c).await.unwrap();
}

/// Count owner records in the same BEGIN IMMEDIATE transaction as the inverse.
pub const ROLLBACK_0129_CHECK: &str = "SELECT
 (SELECT count(*) FROM ledger_whatsapp_goal_receipts)
 +(SELECT count(*) FROM ledger_goal_events WHERE channel IS NOT NULL)";
/// Refuse the DDL-only down-step unless the check returned zero.
pub const ROLLBACK_0129_DDL: &str = "DROP TABLE ledger_whatsapp_goal_receipts;
ALTER TABLE ledger_goal_events DROP COLUMN channel;
DELETE FROM _sqlx_migrations WHERE version=129;";

#[cfg(test)]
pub(super) async fn downgrade_whatsapp_goals(c: &mut super::Conn) {
    use sha2::{Digest, Sha384};
    super::tests_work_contract::downgrade_empty_work_contract(c).await;
    let (version, checksum): (i64, Vec<u8>) = sqlx::query_as(
        "SELECT version,checksum FROM _sqlx_migrations WHERE success=1 ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!(version, 129, "undo later migrations first");
    let expected = Sha384::digest(include_bytes!(
        "../../migrations/0129_whatsapp_goal_commands.sql"
    ));
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let used: i64 = sqlx::query_scalar(ROLLBACK_0129_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(
        used, 0,
        "historical fixture must preserve WhatsApp goal receipts and event channels"
    );
    sqlx::raw_sql(ROLLBACK_0129_DDL).execute(c).await.unwrap();
}
