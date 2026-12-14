//! Verify the exact window evidence before choosing a reconciliation.
use super::*;

pub(super) async fn plan_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    window: Uuid,
    generation: u64,
    decision: Decision,
) -> Result<Planned> {
    if window.is_nil() || generation == 0 || generation >= 9_007_199_254_740_992 {
        return Err(RuntimeStoreError::InvalidInput);
    }
    let w = sqlx::query("SELECT * FROM execution_windows WHERE id=? AND owner_id=? AND conversation_id=? AND generation=?")
        .bind(window.to_string()).bind(owner.to_string()).bind(conversation.to_string())
        .bind(i64::try_from(generation).map_err(db)?)
        .fetch_optional(&mut *tx).await.map_err(db)?.ok_or(RuntimeStoreError::NotFound)?;
    let state: String = w.get("state");
    if state == "closed" {
        let recorded: Option<String> = sqlx::query_scalar(
            "SELECT decision FROM execution_window_reconciliations WHERE window_id=? UNION ALL SELECT decision FROM execution_window_open_failures WHERE window_id=?",
        )
        .bind(window.to_string())
        .bind(window.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        return match recorded {
            Some(d) if d == decision_name(decision) => Ok(Planned::Replay(
                receipt_in(tx, &window.to_string(), true).await?,
            )),
            Some(_) => Err(RuntimeStoreError::Conflict),
            None => Err(RuntimeStoreError::Fenced),
        };
    }
    // Only a window already marked uncertain by a process that does not own it.
    if state != "reconciliation_required" {
        return Err(RuntimeStoreError::Fenced);
    }
    let clock = now(tx).await?;
    let hard_deadline_passed = w.get::<i64, _>("expires_at_ms") <= clock;
    // A window that never ran anything of its own failed to open.
    if let Some(failure) = open::plan(tx, owner, conversation, &w, hard_deadline_passed).await? {
        return Ok(Planned::Plan(failure));
    }
    if w.get::<i64, _>("credential_issued") != 1 || w.get::<i64, _>("credential_bound") != 1 {
        return Err(RuntimeStoreError::Fenced);
    }
    let (Some(context), Some(incarnation), Some(credential_hash)) = (
        w.get::<Option<String>, _>("context_id"),
        w.get::<Option<String>, _>("incarnation_id"),
        w.get::<Option<String>, _>("credential_hash"),
    ) else {
        return Err(RuntimeStoreError::Fenced);
    };
    // No takeover may have happened since: the window's incarnation is current.
    let supervisor =
        sqlx::query("SELECT * FROM production_supervisors WHERE context_id=? AND owner_id=?")
            .bind(&context)
            .bind(owner.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
            .ok_or(RuntimeStoreError::Fenced)?;
    if supervisor.get::<String, _>("incarnation_id") != incarnation {
        return Err(RuntimeStoreError::Fenced);
    }
    let supervisor_generation: i64 = supervisor.get("generation");
    let foreign: i64 = sqlx::query_scalar("SELECT count(*) FROM production_runs r WHERE r.context_id=? AND r.incarnation_id!=? AND NOT EXISTS(SELECT 1 FROM production_terminal_evidence t WHERE t.run_id=r.id)")
        .bind(&context).bind(&incarnation).fetch_one(&mut *tx).await.map_err(db)?;
    if foreign != 0 {
        return Err(RuntimeStoreError::Fenced);
    }
    // A read-only parallel Deep run (slot > 0) settles like any proposal but
    // never anchors the successor lineage.
    let slot = if super::super::parallel_deep::present(tx).await? {
        "(SELECT b.deep_slot FROM session_bindings b WHERE b.id=r.session_id)"
    } else {
        "0"
    };
    let runs = sqlx::query(&format!("SELECT r.*,(SELECT t.terminal_kind FROM production_terminal_evidence t WHERE t.run_id=r.id) AS terminal,{slot} AS parallel_slot FROM production_runs r WHERE r.context_id=? AND r.incarnation_id=? ORDER BY r.scope_sequence,r.id"))
        .bind(&context).bind(&incarnation).fetch_all(&mut *tx).await.map_err(db)?;
    let unresolved: Vec<&SqliteRow> = runs
        .iter()
        .filter(|r| r.get::<Option<String>, _>("terminal").is_none())
        .collect();
    // Workers first: a Deep parent may only be abandoned once each of its
    // admitted children is terminal or planned to fail or be abandoned here.
    let mut fail = Vec::new();
    let mut abandon = Vec::new();
    let workers = unresolved
        .iter()
        .filter(|r| r.get::<&str, _>("role") == "worker");
    for r in workers.clone() {
        if r.get::<&str, _>("state") != "awaiting_acceptance" {
            fail.push(failed_worker(tx, owner, conversation, &context, r, clock).await?);
        }
    }
    let proposals = workers
        .filter(|r| r.get::<&str, _>("state") == "awaiting_acceptance")
        .chain(
            unresolved
                .iter()
                .filter(|r| r.get::<&str, _>("role") != "worker"),
        );
    for r in proposals {
        let run: String = r.get("id");
        if decision != Decision::AbandonUnaccepted
            || r.get::<&str, _>("state") != "awaiting_acceptance"
            || r.get::<String, _>("owner_id") != owner.to_string()
            || r.get::<String, _>("conversation_id") != conversation.to_string()
        {
            return Err(RuntimeStoreError::Fenced);
        }
        let completions: Vec<String> = sqlx::query_scalar("SELECT o.event_id FROM production_observations o JOIN events e ON e.id=o.event_id WHERE o.run_id=? AND o.kind='completed_proposal' AND o.receipt_state='awaiting_acceptance' AND e.owner_id=? AND e.conversation_id=? AND e.kind='provider_observed' AND e.schema_version=5")
            .bind(&run).bind(owner.to_string()).bind(conversation.to_string())
            .fetch_all(&mut *tx).await.map_err(db)?;
        let children: Vec<String> = sqlx::query_scalar("SELECT c.id FROM production_runs c JOIN worker_provider_delegations d ON d.id=c.worker_delegation_id WHERE d.parent_run_id=? AND c.state NOT IN ('cancelled','succeeded')")
            .bind(&run).fetch_all(&mut *tx).await.map_err(db)?;
        let busy: i64 = sqlx::query_scalar("SELECT count(*) FROM session_bindings b JOIN production_readiness rd ON rd.session_id=b.id WHERE b.id=? AND b.owner_id=? AND b.conversation_id=? AND b.generation=? AND b.native_session_id=? AND b.provider_kind=? AND b.role=? AND b.state='busy' AND rd.context_id=? AND rd.incarnation_id=?")
            .bind(r.get::<String, _>("session_id")).bind(owner.to_string()).bind(conversation.to_string())
            .bind(r.get::<i64, _>("binding_generation")).bind(r.get::<String, _>("native_session_id"))
            .bind(r.get::<String, _>("provider_kind")).bind(r.get::<String, _>("role"))
            .bind(&context).bind(&incarnation)
            .fetch_one(&mut *tx).await.map_err(db)?;
        let settled = |c: &String| {
            fail.iter().any(|f| &f.run == c) || abandon.iter().any(|a: &Abandon| &a.run == c)
        };
        // A proposal without one readable completion is settled first.
        if completions.len() != 1 || !children.iter().all(settled) {
            return Err(RuntimeStoreError::Fenced);
        }
        // Readable and acceptable through the owner's surfaces: a Deep or
        // Worker proposal on its own busy session. A Fast proposal of a window
        // no process owns has no readable execution record (its status needs
        // the window's live Fast scope), so the owner cannot accept it.
        let acceptable = r.get::<&str, _>("role") != "fast" && busy == 1;
        abandon.push(Abandon {
            run,
            completion: completions[0].clone(),
            session: r.get("session_id"),
            binding_generation: r.get("binding_generation"),
            acceptable,
            worker: r.get::<&str, _>("role") == "worker",
            fast: r.get::<&str, _>("role") == "fast",
        });
    }
    // Failed or abandoned Workers clear their own effects at commit (the
    // commit rechecks every descendant); anything else pending (tasks,
    // tool effects) still refuses here.
    let settled_workers = abandon.iter().any(|a| a.worker);
    if fail.is_empty()
        && !settled_workers
        && !super::super::terminal_retirement::descendants_clear(tx, &context).await?
    {
        return Err(RuntimeStoreError::Fenced);
    }
    if (!fail.is_empty() || settled_workers)
        && !descendants_clear_except(tx, &context, &fail).await?
    {
        return Err(RuntimeStoreError::Fenced);
    }
    // The successor lineage is anchored on this window's own last canonical
    // Deep turn, never on a read-only parallel slot run.
    let prior = runs
        .iter()
        .rev()
        .find(|r| {
            r.get::<&str, _>("role") == "deep"
                && r.get::<Option<i64>, _>("parallel_slot").unwrap_or(0) == 0
        })
        .ok_or(RuntimeStoreError::Fenced)?;
    let prior_run: String = prior.get("id");
    let member: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM execution_window_inputs WHERE window_id=? AND event_id=?",
    )
    .bind(window.to_string())
    .bind(prior.get::<String, _>("event_id"))
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if member != 1 {
        return Err(RuntimeStoreError::Fenced);
    }
    let (outcome, terminal_event) = match abandon.iter().find(|a| a.run == prior_run) {
        Some(a) => (Outcome::Abandoned, a.completion.clone()),
        None => {
            let t = sqlx::query(
                "SELECT event_id,terminal_kind FROM production_terminal_evidence WHERE run_id=?",
            )
            .bind(&prior_run)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
            .ok_or(RuntimeStoreError::Fenced)?;
            let outcome = match t.get::<&str, _>("terminal_kind") {
                "accepted" => Outcome::Accepted,
                "stopped" => Outcome::Stopped,
                "abandoned" => Outcome::Abandoned,
                // Only a lapsed Deep turn (0054) is a failed prior run.
                "failed" if lapsed_in(tx, &prior_run).await? => Outcome::Failed,
                _ => return Err(RuntimeStoreError::Fenced),
            };
            (outcome, t.get::<String, _>("event_id"))
        }
    };
    let rejected_model_with_only_fast_proposals = !abandon.is_empty()
        && abandon.iter().all(|proposal| proposal.fast && !proposal.acceptable)
        && outcome == Outcome::Failed
        && sqlx::query_scalar::<_, i64>("SELECT count(*) FROM production_failure_classes WHERE event_id=? AND run_id=? AND class='model_unavailable'")
            .bind(&terminal_event)
            .bind(&prior_run)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)? == 1;
    // Already recorded provenance (graceful teardown that lost its window
    // retirement) must name exactly this run; anything else is not ours.
    let provenance: Vec<String> = sqlx::query_scalar("SELECT prior_run_id FROM production_retirement_provenance WHERE context_id=? AND incarnation_id=? AND supervisor_generation=?")
        .bind(&context).bind(&incarnation).bind(supervisor_generation)
        .fetch_all(&mut *tx).await.map_err(db)?;
    if provenance.iter().any(|run| run != &prior_run) {
        return Err(RuntimeStoreError::Fenced);
    }
    let mut release = unconsumed_inputs(tx, window).await?;
    let requeue = slot_returns(tx, window, &context, &incarnation, &abandon).await?;
    release.extend(requeue.iter().map(|(_, event)| event.clone()));
    let ids = |runs: Vec<&String>| {
        runs.into_iter()
            .map(|run| Ok(RunId(run.parse().map_err(db)?)))
            .collect::<Result<Vec<_>>>()
    };
    let abandoned_run_ids = ids(abandon.iter().map(|a| &a.run).collect())?;
    let failed_run_ids = ids(fail.iter().map(|f| &f.run).collect())?;
    Ok(Planned::Plan(Box::new(Plan {
        public: StrandedExecutionWindowPlan {
            window_id: window,
            conversation_id: conversation.clone(),
            generation,
            outcome,
            prior_run_id: Some(RunId(prior_run.parse().map_err(db)?)),
            terminal_event_id: Some(EventId(terminal_event.parse().map_err(db)?)),
            abandoned_run_ids,
            failed_run_ids,
            open_failure_cause: None,
            restored_window_id: None,
            hard_deadline_passed,
        },
        kind: Kind::Turns(Box::new(Turns {
            context,
            incarnation,
            supervisor_generation,
            credential_hash,
            prior_session: prior.get("session_id"),
            provenance_exists: !provenance.is_empty(),
            abandon,
            rejected_model_with_only_fast_proposals,
            fail,
            release,
            requeue,
        })),
        abandon_grace_passed: w.get::<i64, _>("expires_at_ms") + ACCEPTANCE_GRACE_MS <= clock,
    })))
}
