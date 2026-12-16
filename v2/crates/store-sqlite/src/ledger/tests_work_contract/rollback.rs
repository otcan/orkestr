//! Empty historical fixtures only. Live rollback retains the migrated schema
//! and accepted writes; this helper must never erase used autonomy records.
use super::*;

pub(super) async fn later_migrations(c: &mut Conn) {
    let used: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM thread_ask_handoffs)
          +(SELECT count(*) FROM timer_input_supersessions)
          +(SELECT count(*) FROM agent_timer_instruction_updates u
             WHERE NOT EXISTS(SELECT 1 FROM agent_timers a
              WHERE a.owner_id=u.owner_id AND a.namespace=u.namespace))
          +(SELECT count(*) FROM ledger_work_attention
             WHERE dormant_ms IS NOT NULL OR resurfaced_ms IS NOT NULL OR resurface_basis IS NOT NULL)
          +(SELECT count(*) FROM ledger_events WHERE event='request.dormant')",
    )
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!(
        used, 0,
        "historical fixture must retain accepted autonomy history"
    );
    sqlx::raw_sql(
        "DROP TABLE thread_ask_handoffs;
         DROP TABLE timer_input_supersessions;
         CREATE TEMP TABLE retained_timer_instruction_updates AS SELECT * FROM agent_timer_instruction_updates;
         DROP TABLE agent_timer_instruction_updates;",
    )
    .execute(&mut *c)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/0101_agent_timer_instruction_updates.sql"
    ))
    .execute(&mut *c)
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO agent_timer_instruction_updates SELECT * FROM retained_timer_instruction_updates;
         DROP TABLE retained_timer_instruction_updates;
         ALTER TABLE ledger_work_attention DROP COLUMN dormant_ms;
         ALTER TABLE ledger_work_attention DROP COLUMN resurfaced_ms;
         ALTER TABLE ledger_work_attention DROP COLUMN resurface_basis;
         DELETE FROM _sqlx_migrations WHERE version IN (132,133,134);",
    )
    .execute(c)
    .await
    .unwrap();
}
