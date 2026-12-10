//! Latest-only plan metadata, fenced independently of lifecycle observations.
use super::dispatch_authority::RunAuthorityCheck;
use super::*;
use orkestr_v2_contracts::ledger::{
    LedgerAgentPlanItem, AGENT_PLAN_MAX_BYTES, AGENT_PLAN_MAX_ITEMS,
};

const RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
const PRUNE_BATCH: i64 = 64;

impl Store {
    /// Resume the plan sequence from durable metadata if an owned reader is
    /// reattached. This does not establish a dispatch or a new reader.
    pub async fn run_plan_high_water(&self, provider: &ProviderAdmission) -> Result<i64> {
        let context = self.context()?;
        if provider.run.owner_id != context.owner {
            return Err(RuntimeStoreError::Unauthorized);
        }
        sqlx::query_scalar(
            "SELECT coalesce((SELECT p.source_seq FROM ledger_run_plans p
              JOIN production_runs r ON r.id=p.run_id AND r.owner_id=p.owner_id
              WHERE p.owner_id=? AND p.run_id=? AND r.context_id=?),0)",
        )
        .bind(context.owner.to_string())
        .bind(provider.run.run_id.to_string())
        .bind(&context.id)
        .fetch_one(&self.pool)
        .await
        .map_err(db)
    }

    pub async fn observe_run_plan(
        &self,
        provider: &ProviderAdmission,
        source_seq: i64,
        items: &[LedgerAgentPlanItem],
    ) -> Result<()> {
        if provider.run.purpose != AdmissionPurpose::Execution
            || source_seq <= 0
            || items.len() > AGENT_PLAN_MAX_ITEMS
            || items.iter().any(|item| !item.is_bounded())
        {
            return Err(RuntimeStoreError::InvalidInput);
        }
        let json = serde_json::to_string(items).map_err(|_| RuntimeStoreError::InvalidInput)?;
        if json.len() > AGENT_PLAN_MAX_BYTES {
            return Err(RuntimeStoreError::InvalidInput);
        }
        // A deferred transaction authenticates against one read snapshot.
        // If a writer already holds the WAL or changed that snapshot, the
        // upgrade fails immediately instead of queueing ahead of replies.
        let mut tx = self.pool.begin().await.map_err(plan_write_error)?;
        let row = self
            .production_authorized_run_checked(&mut tx, provider, RunAuthorityCheck::PlanMetadata)
            .await?;
        if row.get::<&str, _>("dispatch_state") != "delivery_unknown"
            || !matches!(row.get::<&str, _>("state"), "starting" | "running")
        {
            return Err(RuntimeStoreError::Fenced);
        }
        self.require_observed_native(&mut tx, provider).await?;
        let updated_ms = now(&mut tx).await?;
        let owner = row.get::<&str, _>("owner_id");
        let result = sqlx::query(
            "INSERT INTO ledger_run_plans(owner_id,run_id,conversation_id,provider,items,updated_ms,source_seq)
             VALUES(?,?,?,?,?,?,?)
             ON CONFLICT(owner_id,run_id) DO UPDATE SET
               items=excluded.items, updated_ms=excluded.updated_ms, source_seq=excluded.source_seq
             WHERE excluded.source_seq>ledger_run_plans.source_seq",
        )
        .bind(owner)
        .bind(row.get::<&str, _>("id"))
        .bind(row.get::<&str, _>("conversation_id"))
        .bind(row.get::<&str, _>("provider_kind"))
        .bind(json)
        .bind(updated_ms)
        .bind(source_seq)
        .execute(&mut *tx)
        .await
        .map_err(plan_write_error)?;
        if result.rows_affected() != 0 {
            sqlx::query(
                "DELETE FROM ledger_run_plans WHERE rowid IN (
                   SELECT rowid FROM ledger_run_plans
                   WHERE owner_id=? AND updated_ms<? ORDER BY rowid LIMIT ?
                 )",
            )
            .bind(owner)
            .bind(updated_ms - RETENTION_MS)
            .bind(PRUNE_BATCH)
            .execute(&mut *tx)
            .await
            .map_err(plan_write_error)?;
        }
        tx.commit().await.map_err(plan_write_error)?;
        Ok(())
    }
}

fn plan_write_error(error: sqlx::Error) -> RuntimeStoreError {
    let sqlite_code = error
        .as_database_error()
        .and_then(|error| error.code())
        .and_then(|code| code.parse::<u32>().ok());
    // The low byte is SQLite's primary code, including for extended errors.
    match sqlite_code.map(|code| code & 0xff) {
        Some(5 | 6) => RuntimeStoreError::Busy, // SQLITE_BUSY / SQLITE_LOCKED
        Some(19) => RuntimeStoreError::InvalidInput, // SQLITE_CONSTRAINT
        _ => db(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::production_runtime::{
        ledger_fixture::LedgerCase,
        observation_tests::{consumed, input},
        tests::setup,
    };
    use orkestr_v2_contracts::ledger::LedgerAgentPlanStatus;
    use std::time::Duration;

    #[tokio::test]
    async fn run_plan_write_yields_immediately_to_the_canonical_writer() {
        let f = setup().await;
        let p = consumed(&f).await;
        let tx = f.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let observed = tokio::time::timeout(
            Duration::from_secs(1),
            f.handle.observe_run_plan(&p, 1, &[]),
        )
        .await
        .expect("side metadata must not wait on SQLite's five-second busy timeout");
        assert_eq!(observed, Err(RuntimeStoreError::Busy));
        tx.rollback().await.unwrap();
        f.handle.observe_run_plan(&p, 1, &[]).await.unwrap();
    }

    #[tokio::test]
    async fn plan_constraints_are_invalid_input() {
        let f = setup().await;
        let p = consumed(&f).await;
        sqlx::raw_sql(
            "CREATE TRIGGER reject_test_plan BEFORE INSERT ON ledger_run_plans
             BEGIN SELECT RAISE(ABORT, 'synthetic constraint'); END;",
        )
        .execute(&f.store.pool)
        .await
        .unwrap();
        assert_eq!(
            f.handle.observe_run_plan(&p, 1, &[]).await,
            Err(RuntimeStoreError::InvalidInput)
        );
    }

    #[tokio::test]
    async fn plan_write_prunes_expired_snapshots_and_retains_recent_ones() {
        let case = LedgerCase::new().await;
        let old = case.home().clone();
        let recent = case.conversation("recent-plan").await;
        let updated = case.conversation("new-plan").await;
        for (conversation, input) in [(&old, "old"), (&recent, "recent"), (&updated, "new")] {
            case.running_turn(conversation, input).await;
        }
        case.observe_plan(&old, 1, &[]).await;
        case.observe_plan(&recent, 1, &[]).await;
        sqlx::query("UPDATE ledger_run_plans SET updated_ms=updated_ms-? WHERE conversation_id=?")
            .bind(RETENTION_MS + 60_000)
            .bind(old.to_string())
            .execute(&case.store().pool)
            .await
            .unwrap();

        case.observe_plan(&updated, 1, &[]).await;
        let conversations: Vec<String> =
            sqlx::query_scalar("SELECT conversation_id FROM ledger_run_plans ORDER BY rowid")
                .fetch_all(&case.store().pool)
                .await
                .unwrap();
        assert_eq!(conversations, [recent.to_string(), updated.to_string()]);
        case.finish().await;
    }

    #[tokio::test]
    async fn ordered_plan_upsert_is_fenced_and_independent_of_reply_observations() {
        let f = setup().await;
        let p = consumed(&f).await;
        let item = LedgerAgentPlanItem {
            text: "Review samples".into(),
            status: LedgerAgentPlanStatus::InProgress,
        };
        let mut wrong = p.clone();
        wrong.run.dispatch_fence += 1;
        assert_eq!(
            f.handle
                .observe_run_plan(&wrong, 1, std::slice::from_ref(&item))
                .await,
            Err(RuntimeStoreError::Fenced)
        );
        assert_eq!(f.handle.run_plan_high_water(&p).await.unwrap(), 0);
        f.handle.observe_run_plan(&p, 2, &[item]).await.unwrap();
        let fetch = || async {
            sqlx::query_as::<_, (String, i64, i64)>(
                "SELECT items,updated_ms,source_seq FROM ledger_run_plans WHERE run_id=?",
            )
            .bind(p.run.run_id.to_string())
            .fetch_one(&f.store.pool)
            .await
            .unwrap()
        };
        let saved = fetch().await;
        for stale in [1, 2] {
            f.handle.observe_run_plan(&p, stale, &[]).await.unwrap();
            assert_eq!(fetch().await, saved);
        }
        let second = Store::open(&f.root.join("core.sqlite3")).await.unwrap();
        let attached = f.handle.reattach_supervisor(&second).await.unwrap();
        assert_eq!(attached.run_plan_high_water(&p).await.unwrap(), 2);
        attached.observe_run_plan(&p, 3, &[]).await.unwrap();
        let (items, _, sequence) = fetch().await;
        assert_eq!((items.as_str(), sequence), ("[]", 3));

        for (seq, event) in [
            (1, ProviderEvent::Started),
            (2, ProviderEvent::Progress("Synthetic reply".into())),
            (3, ProviderEvent::CompletedProposal { synthetic: false }),
        ] {
            let receipt = f
                .handle
                .append_provider_event(&f.owner, &p, &input(&p, seq, event))
                .await
                .unwrap();
            assert_eq!(receipt.sequence, seq);
        }
        assert_eq!(
            f.handle.observe_run_plan(&p, 4, &[]).await,
            Err(RuntimeStoreError::Fenced)
        );
    }
}
