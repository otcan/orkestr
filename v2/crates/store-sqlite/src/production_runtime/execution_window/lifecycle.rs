use super::*;
impl Store {
    async fn transition_execution_window(
        &self,
        credential: &str,
        window: Uuid,
        generation: u64,
        boot: &str,
        target: &str,
    ) -> Result<ExecutionWindowStatus> {
        self.worker_credential(credential)?;
        let c = self.context()?;
        let mut tx = self.begin_writer().await?;
        if target == "reconciliation_required" {
            c.authenticate(&mut tx).await?;
        } else {
            c.validate(&mut tx).await?;
        }
        let w = window_in(&mut tx, c, window, generation).await?;
        if w.get::<Option<String>, _>("boot_id").as_deref() != Some(boot)
            || w.get::<Option<String>, _>("credential_hash").as_deref() != Some(&c.token_hash)
            || w.get::<i64, _>("credential_bound") != 1
        {
            return Err(RuntimeStoreError::Fenced);
        }
        let prior = w.get::<&str, _>("state");
        let allowed = match target {
            "active" => {
                matches!(prior, "opening" | "active")
                    && w.get::<i64, _>("work_deadline_ms") > now(&mut tx).await?
            }
            "retiring" => matches!(prior, "active" | "retiring"),
            "reconciliation_required" => prior != "closed",
            _ => false,
        };
        if !allowed {
            return Err(RuntimeStoreError::Fenced);
        }
        let changed = prior != target;
        sqlx::query("UPDATE execution_windows SET state=? WHERE id=?")
            .bind(target)
            .bind(window.to_string())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let w = window_in(&mut tx, c, window, generation).await?;
        let result = status(&w)?;
        tx.commit().await.map_err(db)?;
        if changed {
            self.changes.wake_acceptance();
        }
        Ok(result)
    }
    /// The opener extends its own active window's work deadline (and the exact
    /// 30-second cleanup margin with it) while it still has work. Never past
    /// `max_lifetime_ms` from the opening, never after the current work deadline
    /// passed, and never backwards; a repeated request is idempotent.
    pub async fn extend_execution_window(
        &self,
        credential: &str,
        window: Uuid,
        generation: u64,
        boot: &str,
        work_deadline_ms: i64,
        max_lifetime_ms: i64,
    ) -> Result<ExecutionWindowStatus> {
        self.worker_credential(credential)?;
        if !(EXECUTION_WINDOW_BASE_LIFETIME_MS..=EXECUTION_WINDOW_MAX_LIFETIME_MS)
            .contains(&max_lifetime_ms)
        {
            return Err(RuntimeStoreError::InvalidInput);
        }
        let c = self.context()?;
        let mut tx = self.begin_writer().await?;
        c.validate(&mut tx).await?;
        let w = window_in(&mut tx, c, window, generation).await?;
        if w.get::<Option<String>, _>("boot_id").as_deref() != Some(boot)
            || w.get::<Option<String>, _>("credential_hash").as_deref() != Some(&c.token_hash)
            || w.get::<i64, _>("credential_bound") != 1
            || w.get::<&str, _>("state") != "active"
        {
            return Err(RuntimeStoreError::Fenced);
        }
        let opened = w.get::<i64, _>("opened_at_ms");
        let current = w.get::<i64, _>("work_deadline_ms");
        let ceiling = opened + max_lifetime_ms - EXECUTION_WINDOW_CLEANUP_MS;
        if work_deadline_ms > current {
            if current <= now(&mut tx).await? || work_deadline_ms > ceiling {
                return Err(RuntimeStoreError::Fenced);
            }
            sqlx::query("UPDATE execution_windows SET work_deadline_ms=?,expires_at_ms=? WHERE id=? AND state='active' AND work_deadline_ms=?")
                .bind(work_deadline_ms)
                .bind(work_deadline_ms + EXECUTION_WINDOW_CLEANUP_MS)
                .bind(window.to_string())
                .bind(current)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        let w = window_in(&mut tx, c, window, generation).await?;
        let result = status(&w)?;
        tx.commit().await.map_err(db)?;
        Ok(result)
    }
    pub async fn activate_execution_window(
        &self,
        credential: &str,
        window: Uuid,
        generation: u64,
        boot: &str,
    ) -> Result<ExecutionWindowStatus> {
        self.transition_execution_window(credential, window, generation, boot, "active")
            .await
    }
    pub async fn begin_execution_window_retirement(
        &self,
        credential: &str,
        window: Uuid,
        generation: u64,
        boot: &str,
    ) -> Result<ExecutionWindowStatus> {
        self.transition_execution_window(credential, window, generation, boot, "retiring")
            .await
    }
    pub async fn mark_execution_window_uncertain(
        &self,
        credential: &str,
        window: Uuid,
        generation: u64,
        boot: &str,
    ) -> Result<ExecutionWindowStatus> {
        self.transition_execution_window(
            credential,
            window,
            generation,
            boot,
            "reconciliation_required",
        )
        .await
    }
    /// Trusted teardown only, after original Runtime parent/descendant reap proof.
    /// The separate terminal retirement port must already have committed its
    /// immutable evidence. No process boolean or PID is accepted here.
    pub async fn retire_execution_window(
        &self,
        credential: &str,
        window: Uuid,
        generation: u64,
        boot: &str,
        prior_run: &RunId,
    ) -> Result<(Store, ExecutionWindowRetirement)> {
        self.worker_credential(credential)?;
        let c = self.context()?;
        let mut tx = self.begin_writer().await?;
        c.authenticate(&mut tx).await?;
        let w = window_in(&mut tx, c, window, generation).await?;
        if w.get::<Option<String>, _>("boot_id").as_deref() != Some(boot)
            || w.get::<Option<String>, _>("credential_hash").as_deref() != Some(&c.token_hash)
            || !matches!(
                w.get::<&str, _>("state"),
                "retiring" | "reconciliation_required"
            )
        {
            return Err(RuntimeStoreError::Fenced);
        }
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM production_retirement_provenance p JOIN production_supervisors s ON s.context_id=p.context_id JOIN production_runs r ON r.id=p.prior_run_id JOIN execution_window_inputs i ON i.event_id=r.event_id WHERE p.context_id=? AND p.incarnation_id=? AND p.supervisor_generation=? AND p.prior_run_id=? AND s.incarnation_id=p.incarnation_id AND s.generation=p.supervisor_generation AND s.lease_deadline_ms=0 AND i.window_id=?")
            .bind(&c.id).bind(&c.incarnation).bind(c.generation).bind(prior_run.to_string()).bind(window.to_string()).fetch_one(&mut *tx).await.map_err(db)?;
        if count != 1
            || !super::super::terminal_retirement::descendants_clear(&mut tx, &c.id).await?
        {
            return Err(RuntimeStoreError::Fenced);
        }
        let terminal = sqlx::query("SELECT t.event_id,t.terminal_kind FROM production_terminal_evidence t JOIN production_retirement_provenance p ON p.prior_run_id=t.run_id AND p.terminal_event_id=t.event_id WHERE t.run_id=? AND p.context_id=? AND p.incarnation_id=? AND p.supervisor_generation=?")
            .bind(prior_run.to_string()).bind(&c.id).bind(&c.incarnation).bind(c.generation)
            .fetch_optional(&mut *tx).await.map_err(db)?.ok_or(RuntimeStoreError::Fenced)?;
        let terminal_event = EventId(terminal.get::<String, _>("event_id").parse().map_err(db)?);
        let outcome: String = terminal.get("terminal_kind");
        if !matches!(outcome.as_str(), "accepted" | "stopped") {
            return Err(RuntimeStoreError::Fenced);
        }
        // The manager can already own the join key and event. Keep that
        // association intact after a platform Stop.
        let keep_joins = outcome == "stopped"
            && hold_joined_after_platform_stop(&mut tx, window, prior_run).await?;
        if !keep_joins {
            let unstarted: Vec<String> = sqlx::query_scalar(
                "SELECT event_id FROM execution_window_inputs WHERE window_id=? ORDER BY rowid",
            )
            .bind(window.to_string())
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
            for event in &unstarted {
                if super::admission::release_unstarted(&mut tx, window, event, true).await? {
                    super::admission::requeue_unstarted(&mut tx, window, event).await?;
                }
            }
        }
        sqlx::query("UPDATE execution_windows SET state='closed',terminal_run_id=? WHERE id=?")
            .bind(prior_run.to_string())
            .bind(window.to_string())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let conversation =
            ConversationId(w.get::<String, _>("conversation_id").parse().map_err(db)?);
        self.commit_inbox(tx, &conversation).await.map_err(db)?;
        self.changes.wake_window_dispatch();
        // Retain the existing authenticated retirement identity, not a newly
        // minted token/budget. The next issuance is separately one-shot.
        Ok((
            self.clone(),
            ExecutionWindowRetirement {
                secret: credential.into(),
                run: prior_run.clone(),
                terminal_event,
                outcome,
            },
        ))
    }
}

/// Keep every still-waiting join on the platform-stopped window, including
/// joins made while its last run was stopping. The cut is scoped to these
/// associations, so an ordinary queued input can still open the successor.
pub(super) async fn hold_joined_after_platform_stop(
    tx: &mut SqliteConnection,
    window: Uuid,
    run: &RunId,
) -> Result<bool> {
    let run = run.to_string();
    let cancellation: Option<(String, String)> =
        sqlx::query_as("SELECT event_id,request_key FROM production_cancellations WHERE run_id=?")
            .bind(&run)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    let Some((cut, key)) = cancellation else {
        return Ok(false);
    };
    if !super::super::stop_origin::platform_cut(&key) {
        return Ok(false);
    }

    // This retirement boundary reaches at least the cancellation event itself.
    // The refusal path uses that distinction to preserve earlier Stop holds.
    sqlx::query("INSERT INTO production_stop_boundaries(event_id,owner_id,conversation_id,run_id,through_scope_sequence)
        SELECT ?1,w.owner_id,w.conversation_id,?2,c.sequence FROM execution_windows w
        JOIN conversations c ON c.id=w.conversation_id WHERE w.id=?3
        ON CONFLICT(event_id) DO NOTHING")
        .bind(&cut).bind(run).bind(window.to_string())
        .execute(&mut *tx).await.map_err(db)?;
    sqlx::query("INSERT INTO production_held_inputs(event_id,conversation_id,scope_sequence,message_id,boundary_event_id,reason)
        SELECT i.event_id,i.conversation_id,i.sequence,i.message_id,b.event_id,'stop_boundary'
        FROM production_stop_boundaries b JOIN reasoning_inbox i ON i.conversation_id=b.conversation_id
        JOIN execution_window_inputs wi ON wi.event_id=i.event_id AND wi.window_id=?1
        WHERE b.event_id=?2 AND i.state IN ('queued','claimed')
          AND i.sequence<=b.through_scope_sequence
        ON CONFLICT(event_id) DO NOTHING")
        .bind(window.to_string()).bind(cut)
        .execute(&mut *tx).await.map_err(db)?;
    Ok(true)
}

impl Store {
    /// Negative-only cold-start reconciliation. Original browser auth cannot
    /// recover a lost private token, close terminal evidence, or create budget.
    pub async fn reconcile_execution_window_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        window: Uuid,
        generation: u64,
    ) -> Result<ExecutionWindowStatus> {
        let mut tx = self.begin_writer().await?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        let w = sqlx::query("SELECT * FROM execution_windows WHERE id=? AND owner_id=? AND conversation_id=? AND generation=?")
            .bind(window.to_string()).bind(owner.to_string()).bind(conversation.to_string())
            .bind(i64::try_from(generation).map_err(db)?).fetch_optional(&mut *tx).await.map_err(db)?
            .ok_or(RuntimeStoreError::Fenced)?;
        if w.get::<&str, _>("state") == "closed" {
            return Err(RuntimeStoreError::Fenced);
        }
        sqlx::query("UPDATE execution_windows SET state='reconciliation_required' WHERE id=?")
            .bind(window.to_string())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let mut result = status(&w)?;
        result.state = ExecutionWindowState::ReconciliationRequired;
        tx.commit().await.map_err(db)?;
        Ok(result)
    }
}
