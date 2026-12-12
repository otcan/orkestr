//! Recover missed completion observations from the canonical ledger. Only the
//! authenticated timer supervisor calls this module, for its configured pilot.
//! It records a system fact and uses the existing scheduling/admission path;
//! it never fabricates an owner message, a running agent, or a new task.
use super::goal_completion::{ready_successor, ReadySuccessor, SuccessorSelection, MARKER};
use super::*;

const PAGE: i64 = 8;

pub(crate) async fn recover(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
) -> Result<u32> {
    if !enrolled(c, owner, conversation).await?
        || !goals::enabled(c, owner, conversation).await?
        || system_limits::limits_in(c, owner, conversation)
            .await?
            .0
            .disabled()
    {
        return Ok(0);
    }
    let cursor: Option<i64> = sqlx::query_scalar(
        "SELECT last_sequence FROM ledger_goal_recovery_cursors WHERE owner_id=? AND conversation_id=?",
    ).bind(owner).bind(conversation).fetch_optional(&mut *c).await.map_err(unavailable)?;
    // Page over facts, not just currently eligible items. A blocked old item
    // cannot starve later ones. Wrap after the last page so changed conditions
    // are reconsidered, while satisfied dependencies never produce duplicates.
    let events: Vec<(String, i64)> = sqlx::query_as(
        "SELECT t.id,e.sequence FROM ledger_events e
         JOIN ledger_tasks t ON t.id=e.entity_id AND t.owner_id=e.owner_id
           AND t.conversation_id=e.conversation_id
         WHERE e.owner_id=? AND e.conversation_id=? AND e.entity='task'
           AND e.event='task.completed' AND e.entity_revision=t.revision
           AND t.lifecycle='completed' AND e.sequence>?
         ORDER BY e.sequence LIMIT ?",
    )
    .bind(owner)
    .bind(conversation)
    .bind(cursor.unwrap_or(0))
    .bind(PAGE)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let mut recovered = 0;
    for (source, sequence) in &events {
        let source = LedgerTaskId(Uuid::parse_str(source).map_err(unavailable)?);
        recovered += u32::from(recover_one(c, owner, conversation, source, *sequence, now).await?);
    }
    let next = events.last().map(|(_, sequence)| *sequence).unwrap_or(0);
    sqlx::query("INSERT INTO ledger_goal_recovery_cursors(owner_id,conversation_id,last_sequence,updated_ms) VALUES(?,?,?,?) ON CONFLICT(owner_id,conversation_id) DO UPDATE SET last_sequence=excluded.last_sequence,updated_ms=excluded.updated_ms")
        .bind(owner).bind(conversation).bind(next).bind(now).execute(c).await.map_err(unavailable)?;
    Ok(recovered)
}

async fn recover_one(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    source: LedgerTaskId,
    source_event: i64,
    now: i64,
) -> Result<bool> {
    let selection = ready_successor(c, owner, conversation, source).await?;
    if matches!(selection, SuccessorSelection::Deferred) {
        return Ok(false);
    }
    if !super::goal_recovery_evidence::current(
        c,
        owner,
        conversation,
        source,
        source_event,
        selection.candidate(),
        now,
    )
    .await?
    {
        return Ok(false);
    }
    let source_task = rows::load_task(c, owner, source.0).await?;
    let Some(completion) = source_task.completion.as_ref() else {
        return Ok(false);
    };
    if completion.evidence.is_empty() {
        return Ok(false);
    }
    let Some(stop_cut) = super::goal_completion_fence::cut(c, owner, &source_task).await? else {
        return Ok(false);
    };
    let revoked: bool = sqlx::query_scalar(&format!(
        "SELECT {}",
        crate::history_import::timers::input::stop_revoked("?1", "?2", "?3")
    ))
    .bind(owner)
    .bind(conversation)
    .bind(stop_cut)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if revoked {
        // This exact completion has been examined and permanently fenced by
        // the owner. Retain the upstream audit without scheduling any work.
        Log {
            owner,
            actor: LedgerActor::System,
            channel: LedgerChannel::System,
            command_id: &format!("t32:{source_event}:reconcile"),
            now,
        }
        .append(
            c,
            conversation,
            "task",
            &source.to_string(),
            source_task.revision,
            super::goal_completion::RECONCILED,
        )
        .await?;
        return Ok(false);
    }
    let candidate = match selection {
        SuccessorSelection::Ready(candidate) => candidate,
        SuccessorSelection::Deferred => return Ok(false),
        SuccessorSelection::NoSelection(finding) => {
            let log = Log {
                owner,
                actor: LedgerActor::System,
                channel: LedgerChannel::System,
                command_id: &format!("t32:{source_event}:reconcile"),
                now,
            };
            log.append(
                c,
                conversation,
                "task",
                &source.to_string(),
                source_task.revision,
                super::goal_completion::RECONCILED,
            )
            .await?;
            // Readback reuses the authenticated completion and durable Stop
            // fence above. It cannot grant work or undo the recorded claim.
            if let Err(error) = super::goal_completion::disposition::record(
                c,
                &log,
                conversation,
                source_event,
                &rows::ref_of_task(&source_task),
                finding,
                Some(completion.completed_ms),
            )
            .await
            {
                eprintln!("goal completion check evidence unavailable: {error:?}");
            }
            return Ok(false);
        }
    };
    let ReadySuccessor {
        target,
        dependency,
        goal,
        goal_revision,
        target_revision,
    } = candidate;
    if !command::blockers(c, owner, target, None).await?.is_empty()
        || super::goal_completion::pending_follow_up(c, owner, &goal).await?
    {
        return Ok(false);
    }
    let task = rows::load_task(c, owner, target.0).await?;
    let carried: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_continuations WHERE owner_id=?1 AND task_id=?2 AND state IN ('pending','queued','carried','started'))
         OR EXISTS(SELECT 1 FROM ledger_system_continuations WHERE owner_id=?1 AND task_id=?2 AND state='scheduled')",
    ).bind(owner).bind(target.to_string()).fetch_one(&mut *c).await.map_err(unavailable)?;
    if carried {
        return Ok(false);
    }
    if let Some(run) = completion.run_id {
        let caused: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_system_continuations WHERE owner_id=? AND created_run_id=? AND cause='dependency_satisfied'")
            .bind(owner).bind(run.to_string()).fetch_one(&mut *c).await.map_err(unavailable)?;
        if caused >= i64::from(LEDGER_SYSTEM_PER_RUN_MAX) {
            return Ok(false);
        }
    }
    let (limits, _) = system_limits::limits_in(c, owner, conversation).await?;
    let hop = system_limits::chain(c, owner, conversation).await?;
    let dependency_id: String = sqlx::query_scalar("SELECT id FROM ledger_dependencies WHERE owner_id=? AND task_id=? AND dependency_key=? AND state='waiting'")
        .bind(owner).bind(target.to_string()).bind(&dependency).fetch_one(&mut *c).await.map_err(unavailable)?;
    let command_id = format!("t32:{source_event}:{goal}:{target_revision}");
    if hop >= i64::from(limits.max_hops) {
        system_limits::open_direction(
            c,
            owner,
            &task,
            &dependency_id,
            "continue the recorded same-goal successor",
            limits.max_hops,
            completion.run_id,
            Some(&command_id),
            now,
        )
        .await?;
        return Ok(false);
    }
    let evidence = serde_json::to_string(&vec![Evidence {
        kind: EvidenceKind::Receipt,
        reference: format!("ledger-event:{source_event}"),
        sha256: None,
        validation: "Core recovered the committed upstream task completion.".into(),
    }])
    .map_err(unavailable)?;
    let changed = sqlx::query("UPDATE ledger_dependencies SET state='satisfied',satisfied_by='system',satisfied_run_id=NULL,satisfied_system_id=NULL,satisfied_version=?,evidence=?,satisfied_reason=?,satisfied_ms=?,updated_ms=? WHERE id=? AND owner_id=? AND state='waiting'")
        .bind(source_task.revision).bind(evidence).bind("The recorded upstream task completed.")
        .bind(now).bind(now).bind(&dependency_id).bind(owner).execute(&mut *c).await.map_err(unavailable)?.rows_affected();
    if changed != 1 {
        return Err(ResourceError::Conflict("goal_recovery_changed"));
    }
    let log = Log {
        owner,
        actor: LedgerActor::System,
        channel: LedgerChannel::System,
        command_id: &command_id,
        now,
    };
    log.append(
        c,
        conversation,
        "task",
        &target.to_string(),
        task.revision,
        "dependency.satisfied",
    )
    .await?;
    let scheduled = wait::schedule_with_log(
        c,
        &log,
        wait::Schedule {
            task: &task,
            cause: SystemCause::DependencySatisfied,
            dependency: &dependency_id,
            parent: None,
            hop,
            due_ms: now,
            run: completion.run_id,
        },
        Some(stop_cut),
    )
    .await?;
    log.append(
        c,
        conversation,
        "continuation",
        &scheduled.id.to_string(),
        goal_revision,
        MARKER,
    )
    .await?;
    Log {
        command_id: &format!("t32:{source_event}:reconcile"),
        ..log
    }
    .append(
        c,
        conversation,
        "task",
        &source.to_string(),
        source_task.revision,
        super::goal_completion::RECONCILED,
    )
    .await?;
    Ok(true)
}
