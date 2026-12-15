use super::*;

pub(super) fn result_ref(task: LedgerTaskId, revision: i64, evidence_id: Uuid) -> WorkRevision {
    WorkRevision {
        subject: WorkSubject::Task { id: task },
        revision,
        evidence_id: Some(evidence_id),
    }
}

pub(super) async fn for_iteration(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &ContinuousGoalResult,
    task: &LedgerTask,
    run: Uuid,
    input: Uuid,
) -> Result<Uuid> {
    let here = task.conversation_id.to_string();
    if !command.evidence_id.is_nil() {
        // Progress marks already deduplicate the checkpoint fingerprint. A
        // different receipt or summary for the same checkpoint is no progress.
        let mark: Option<(bool, bool)> = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM ledger_goal_iterations i
                 JOIN ledger_progress_marks previous ON previous.owner_id=i.owner_id AND previous.evidence_id=i.evidence_id
                 WHERE i.owner_id=p.owner_id AND i.goal_id=?6 AND i.task_id=p.subject_id
                   AND previous.kind=p.kind AND previous.fingerprint=p.fingerprint),
               ((p.verified=1 AND p.occurred_ms>=(SELECT CAST(unixepoch(occurred_at,'subsec')*1000 AS INTEGER) FROM events WHERE id=r.event_id))
                OR (p.kind='checkpoint' AND e.kind='receipt' AND EXISTS (
                  SELECT 1 FROM ledger_events k JOIN ledger_events scoped ON scoped.owner_id=k.owner_id
                    AND scoped.conversation_id=k.conversation_id AND scoped.entity_id=k.entity_id
                    AND scoped.entity_revision=k.entity_revision
                  WHERE k.owner_id=r.owner_id AND k.conversation_id=r.conversation_id AND k.entity_id=?4
                    AND k.event='task.checkpointed' AND CAST(k.sequence AS TEXT)=e.source_id
                    AND scoped.event='task.work_turn_checkpoint' AND scoped.command_id='work-turn:'||r.id)))
             FROM production_runs r
             JOIN ledger_progress_marks p ON p.owner_id=r.owner_id AND p.conversation_id=r.conversation_id
             JOIN ledger_evidence_refs e ON e.owner_id=p.owner_id AND e.id=p.evidence_id
             WHERE r.id=?1 AND r.owner_id=?2 AND r.conversation_id=?3 AND r.role='deep' AND r.deep_slot=0
               AND p.subject_kind='task' AND p.subject_id=?4 AND p.evidence_id=?5",
        )
        .bind(run.to_string()).bind(&ctx.owner).bind(&here).bind(task.id.to_string())
        .bind(command.evidence_id.to_string()).bind(command.goal_id.to_string())
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
        match mark {
            Some((true, _)) => {}
            Some((false, true)) => return Ok(command.evidence_id),
            _ => {
                return Err(ResourceError::Conflict(
                    "continuous_result_requires_checkpoint_evidence",
                ))
            }
        }
    }

    // Keep an immutable run reference for the attempt. It deliberately has
    // no progress mark, and its own ID lets repeated results be recorded.
    let action: Option<String> = sqlx::query_scalar(
        "SELECT json_extract(i.decision,'$.action') FROM ledger_goal_iterations i
         JOIN ledger_system_continuations s ON s.id=i.execution_id AND s.owner_id=i.owner_id
         WHERE i.owner_id=? AND i.goal_id=? AND s.message_id=?
           AND json_extract(i.decision,'$.state')='continue'",
    )
    .bind(&ctx.owner)
    .bind(command.goal_id.to_string())
    .bind(input.to_string())
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    record_attempt(
        c,
        &ctx.log(),
        task,
        run,
        action
            .as_deref()
            .or(task.checkpoint.as_deref())
            .unwrap_or(&task.title),
    )
    .await
}

pub(super) async fn record_attempt(
    c: &mut Conn,
    log: &Log<'_>,
    task: &LedgerTask,
    run: Uuid,
    attempted: &str,
) -> Result<Uuid> {
    let attempted = attempted.split_whitespace().collect::<Vec<_>>().join(" ");
    let attempted: String = attempted.chars().take(120).collect();
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO ledger_evidence_refs(id,owner_id,conversation_id,task_id,kind,source_id,source_ms,
         reason,recorded_by,recorded_ms,command_id) VALUES(?,?,?,?,'run',?,?,?,'system',?,?)",
    ).bind(id.to_string()).bind(log.owner).bind(task.conversation_id.to_string()).bind(task.id.to_string())
        .bind(run.to_string()).bind(log.now).bind(attempted).bind(log.now).bind(log.command_id)
        .execute(c).await.map_err(unavailable)?;
    Ok(id)
}

pub(super) async fn stalled(c: &mut Conn, owner: &str, goal: &str, evidence: &str) -> Result<bool> {
    // A changed goal or standing task starts a fresh sequence of attempts.
    sqlx::query_scalar(
        "SELECT coalesce((SELECT current_empty AND previous_empty FROM (
           SELECT NOT EXISTS(SELECT 1 FROM ledger_progress_marks p WHERE p.evidence_id=i.evidence_id) AS current_empty,
             (SELECT NOT EXISTS(SELECT 1 FROM ledger_progress_marks p WHERE p.evidence_id=old.evidence_id)
              FROM ledger_goal_iterations old WHERE old.owner_id=i.owner_id AND old.goal_id=i.goal_id
                AND old.rowid<i.rowid AND old.policy_revision=i.policy_revision
                AND old.goal_revision=i.goal_revision ORDER BY old.rowid DESC LIMIT 1) AS previous_empty
           FROM ledger_goal_iterations i WHERE i.owner_id=? AND i.goal_id=? AND i.evidence_id=?
         )),0)",
    ).bind(owner).bind(goal).bind(evidence).fetch_one(c).await.map_err(unavailable)
}
