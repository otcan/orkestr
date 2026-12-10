use super::admission::envelope;
use super::*;
use crate::runtime::ledger::{self, hash, secret, Ledger};
use sqlx::sqlite::SqliteRow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RunAuthorityCheck {
    Execution,
    Cancellation,
    PlanMetadata,
}

impl Store {
    pub(crate) async fn check_context_in(
        &self,
        conn: &mut SqliteConnection,
        owner: &OwnerId,
    ) -> Result<()> {
        if let Some(c) = &self.authority {
            if c.owner != *owner {
                return Err(RuntimeStoreError::Unauthorized);
            }
            c.validate(conn).await?;
        }
        Ok(())
    }
    pub(super) async fn production_authorized_run(
        &self,
        conn: &mut SqliteConnection,
        p: &ProviderAdmission,
    ) -> Result<SqliteRow> {
        self.production_authorized_run_checked(conn, p, RunAuthorityCheck::Execution)
            .await
    }
    // Negative authority only: used solely by the existing cancellation writer.
    // Workspace revocation must not prevent issuing owned cleanup control.
    pub(super) async fn production_authorized_run_for_cancel(
        &self,
        conn: &mut SqliteConnection,
        p: &ProviderAdmission,
    ) -> Result<SqliteRow> {
        self.production_authorized_run_checked(conn, p, RunAuthorityCheck::Cancellation)
            .await
    }
    pub(super) async fn production_authorized_run_checked(
        &self,
        conn: &mut SqliteConnection,
        p: &ProviderAdmission,
        check: RunAuthorityCheck,
    ) -> Result<SqliteRow> {
        let c = self.context()?;
        c.validate(conn).await?;
        if p.run.owner_id != c.owner {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let row =
            sqlx::query("SELECT * FROM production_runs WHERE id=? AND owner_id=? AND context_id=?")
                .bind(p.run.run_id.to_string())
                .bind(c.owner.to_string())
                .bind(&c.id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(db)?
                .ok_or(RuntimeStoreError::NotFound)?;
        self.window_effect_in(
            conn,
            p,
            row.get("event_id"),
            check == RunAuthorityCheck::Cancellation
                || p.run.purpose != AdmissionPurpose::Execution,
        )
        .await?;
        if row.get::<String, _>("incarnation_id") != c.incarnation {
            return Err(RuntimeStoreError::Fenced);
        }
        if !matches!(
            row.get::<&str, _>("state"),
            "starting" | "running" | "cancel_requested"
        ) {
            return Err(RuntimeStoreError::Fenced);
        }
        let mut canonical = envelope(&row)?;
        if row.get::<&str, _>("state") == "cancel_requested" {
            canonical.run.purpose = AdmissionPurpose::CancellationAcknowledgement;
        }
        if canonical.run.dispatch_fence != p.run.dispatch_fence {
            return Err(RuntimeStoreError::Fenced);
        }
        if canonical.run.lease_generation != p.run.lease_generation {
            return Err(RuntimeStoreError::StaleLease);
        }
        if canonical != *p {
            return Err(RuntimeStoreError::Conflict);
        }
        if p.run.lease_deadline_ms <= now(conn).await? {
            return Err(RuntimeStoreError::Expired);
        }
        let ready:i64=sqlx::query_scalar("SELECT count(*) FROM session_bindings b JOIN production_readiness r ON r.session_id=b.id WHERE b.id=? AND b.owner_id=? AND b.conversation_id=? AND b.role=? AND b.state='busy' AND b.generation=? AND b.provider_kind=? AND b.provider_namespace=? AND b.native_session_id=? AND r.context_id=? AND r.incarnation_id=?")
            .bind(p.run.session_id.to_string()).bind(c.owner.to_string()).bind(p.run.conversation_id.to_string()).bind(match p.run.role { Role::Deep => "deep", Role::Fast => "fast", Role::Worker => "worker" }).bind(i64::try_from(p.binding.generation).map_err(db)?)
            .bind(provider_name(c.provider)?).bind(&c.namespace).bind(&p.run.native_session_id).bind(&c.id).bind(&c.incarnation).fetch_one(&mut *conn).await.map_err(db)?;
        if ready != 1 {
            return Err(RuntimeStoreError::Fenced);
        }
        // Timer disable/rollback fences even an already-admitted input. Keep
        // cancellation authority usable so an owned process can still be stopped.
        if p.run.purpose == AdmissionPurpose::Execution {
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            if check != RunAuthorityCheck::Cancellation {
                self.validate_workspace_binding_for_run(conn, &p.binding, check)
                    .await?;
            }
            let held: i64 =
                sqlx::query_scalar("SELECT count(*) FROM ordinary_input_holds WHERE event_id=?")
                    .bind(row.get::<String, _>("event_id"))
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(db)?;
            if held != 0 {
                return Err(RuntimeStoreError::Fenced);
            }
        }
        if p.run.role == Role::Worker {
            // Worker authorization also validates its canonical Deep parent.
            // Keep that nested SQL state machine off every caller's stack,
            // including the Deep branch that never polls Worker lineage.
            // Cancellation retains the original parent execution checks.
            let parent_check = if check == RunAuthorityCheck::PlanMetadata {
                check
            } else {
                RunAuthorityCheck::Execution
            };
            Box::pin(self.worker_lineage_in(conn, &row, parent_check)).await?;
            let task_key: String = sqlx::query_scalar(
                "SELECT request_key FROM worker_provider_delegations WHERE id=?",
            )
            .bind(row.get::<&str, _>("worker_delegation_id"))
            .fetch_one(&mut *conn)
            .await
            .map_err(db)?;
            if p.run.purpose == AdmissionPurpose::Execution && task_key.starts_with("task:") {
                // A budget is effective immediately, including before the first
                // renewal. Cancellation remains usable for owned cleanup.
                let deadline: Option<i64> = sqlx::query_scalar(
                    "SELECT min(t.created_at_ms+t.execution_budget_ms,coalesce(b.deadline_ms,t.created_at_ms+t.execution_budget_ms)) FROM worker_tasks t LEFT JOIN worker_running_budgets b ON b.task_id=t.id WHERE t.delegation_id=(SELECT worker_delegation_id FROM production_runs WHERE id=?) AND t.execution_budget_ms IS NOT NULL"
                ).bind(p.run.run_id.to_string()).fetch_optional(&mut *conn).await.map_err(db)?.flatten();
                if let Some(deadline) = deadline {
                    if deadline <= now(conn).await? {
                        return Err(RuntimeStoreError::Expired);
                    }
                }
            }
        }
        Ok(row)
    }
    pub(crate) async fn production_reserve(
        &self,
        candidate: &RunAdmissionResult,
        key: &str,
    ) -> Result<DispatchClaimResult> {
        if !valid(key) {
            return Err(RuntimeStoreError::InvalidInput);
        }
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        let workspace = self
            .check_binding_before_writer(&candidate.provider.binding)
            .await?;
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        let store = &*workspace;
        #[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
        let store = self;
        let mut tx = store.begin_writer().await?;
        let row = store
            .production_authorized_run(&mut tx, &candidate.provider)
            .await?;
        if candidate.provider.run.purpose != AdmissionPurpose::Execution {
            return Err(RuntimeStoreError::Fenced);
        }
        if candidate.run_state != RunState::Starting {
            return Err(RuntimeStoreError::Conflict);
        }
        match row.get::<&str, _>("dispatch_state") {
            "delivery_unknown" | "quarantined" => {
                return Ok(DispatchClaimResult::ReconciliationRequired)
            }
            _ => {}
        }
        if candidate.disposition != AdmissionDisposition::FreshCandidate {
            return Ok(DispatchClaimResult::Replay);
        }
        let token = candidate
            .candidate_key
            .as_deref()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(RuntimeStoreError::InvalidInput)?;
        if row.get::<Option<String>, _>("candidate_hash")
            != Some(hash("production-candidate-v1", &[token]))
        {
            return Err(RuntimeStoreError::Conflict);
        }
        if row.get::<&str, _>("dispatch_state") == "reserved" {
            if row.get::<Option<String>, _>("reserve_key").as_deref() != Some(key) {
                return Err(RuntimeStoreError::Conflict);
            }
            return Ok(DispatchClaimResult::Replay);
        }
        let reservation = secret();
        ledger::reserve(
            &mut tx,
            Ledger::Production,
            &candidate.provider.run.run_id.to_string(),
            &hash("production-reservation-v1", &[&reservation]),
            key,
        )
        .await?;
        #[cfg(all(test, unix))]
        super::process_tests::checkpoint("reserve-before-commit");
        #[cfg(feature = "fixture-test-controls")]
        self.production_checkpoint("reserve-before-commit").await?;
        tx.commit().await.map_err(db)?;
        #[cfg(all(test, unix))]
        super::process_tests::checkpoint("reserve-after-commit");
        #[cfg(feature = "fixture-test-controls")]
        self.production_checkpoint("reserve-after-commit").await?;
        Ok(DispatchClaimResult::Reserved(Box::new(DispatchClaim {
            provider: candidate.provider.clone(),
            reservation_key: reservation,
        })))
    }
}
