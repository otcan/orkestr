//! First T-32 pilot: advance one already planned, owner-linked task after
//! its recorded upstream task completes. The normal ledger owns both
//! command receipts and the timer supervisor remains the only launcher.
use super::*;

pub(crate) mod disposition;
mod recovery;
pub(crate) use recovery::recover;

const MARKER: &str = "continuation.goal_completion_scheduled";
const RECONCILED: &str = "task.goal_completion_reconciled";
const DEFERRED: &str = "task.goal_completion_deferred";

enum Decision {
    Reconciled,
    Deferred,
    NoSelection(GoalCompletionFinding),
}

#[derive(sqlx::FromRow)]
struct Candidate {
    target: String,
    dependency: String,
    goal: String,
    goal_revision: i64,
    target_revision: i64,
}

pub(super) async fn follow_up(
    c: &mut Transaction<'_, Sqlite>,
    caller: &Caller,
    conversation: &ConversationId,
    completed: &LedgerReceipt,
) -> Result<()> {
    if !completed.applied || completed.duplicate || completed.kind != "task.complete" {
        return Ok(());
    }
    let Some(source) = &completed.task else {
        return Ok(());
    };
    reconcile(c, caller, conversation, completed, source, None).await
}

async fn reconcile(
    c: &mut Transaction<'_, Sqlite>,
    caller: &Caller,
    conversation: &ConversationId,
    completed: &LedgerReceipt,
    source: &TaskRef,
    recovery: Option<&recovery::Source>,
) -> Result<()> {
    let owner = caller.owner().to_string();
    let conversation = conversation.to_string();
    let source_id = source.id.to_string();
    let claim = format!("t32:{}:reconcile", completed.event_sequence);
    let claimed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_events
         WHERE entity_id=? AND owner_id=? AND conversation_id=? AND entity='task'
           AND event=? AND actor='system' AND channel='system' AND command_id=?)",
    )
    .bind(&source_id)
    .bind(&owner)
    .bind(&conversation)
    .bind(RECONCILED)
    .bind(&claim)
    .fetch_one(&mut **c)
    .await
    .map_err(unavailable)?;
    if claimed {
        return Ok(());
    }
    // Both paths run in a writer transaction. A temporary blocker keeps the
    // completion eligible for the timer's bounded retry instead of consuming it.
    let decision =
        schedule_successor(c, caller, &conversation, completed, source, recovery).await?;
    let log = Log {
        owner: &owner,
        actor: LedgerActor::System,
        channel: LedgerChannel::System,
        command_id: &claim,
        now: now_ms(),
    };
    log.append(
        c,
        &conversation,
        "task",
        &source_id,
        source.revision,
        match decision {
            Decision::Deferred => DEFERRED,
            _ => RECONCILED,
        },
    )
    .await?;
    if let Decision::NoSelection(finding) = decision {
        // This readback is supplemental to the already recorded decision.
        // Its failure must not make an authenticated completion retry.
        if let Err(error) = disposition::record(
            c,
            &log,
            &conversation,
            completed.event_sequence,
            source,
            finding,
            recovery.map(recovery::Source::occurred_ms),
        )
        .await
        {
            eprintln!("goal completion check evidence unavailable: {error:?}");
        }
    }
    Ok(())
}

async fn schedule_successor(
    c: &mut Transaction<'_, Sqlite>,
    caller: &Caller,
    conversation: &str,
    completed: &LedgerReceipt,
    source: &TaskRef,
    recovery: Option<&recovery::Source>,
) -> Result<Decision> {
    let owner = caller.owner().to_string();
    let candidates: Vec<Candidate> = sqlx::query_as(
        "SELECT t.id AS target,d.dependency_key AS dependency,g.id AS goal,
                g.revision AS goal_revision,t.revision AS target_revision
         FROM ledger_dependencies d
         JOIN ledger_tasks t ON t.id=d.task_id AND t.owner_id=d.owner_id
           AND t.conversation_id=d.conversation_id
         JOIN ledger_task_goal_links a ON a.task_id=d.upstream_task_id AND a.owner_id=d.owner_id
           AND a.set_by='owner'
         JOIN ledger_task_goal_links b ON b.task_id=t.id AND b.owner_id=t.owner_id
           AND b.goal_id=a.goal_id AND b.set_by='owner'
         JOIN ledger_goals g ON g.id=b.goal_id AND g.owner_id=b.owner_id
           AND g.conversation_id=t.conversation_id
         JOIN ledger_goal_settings settings ON settings.owner_id=g.owner_id
           AND settings.conversation_id=g.conversation_id
         WHERE d.owner_id=?1 AND d.conversation_id=?2 AND d.upstream_task_id=?3
           AND d.kind='task_outcome' AND d.state='waiting'
           AND t.created_by='owner' AND t.lifecycle='active' AND t.control='enabled'
           AND g.source_failure IS NULL AND json_extract(g.state,'$.status')='active'
           AND json_array_length(g.state,'$.blockers')=0
           AND NOT EXISTS(SELECT 1 FROM ledger_dependencies other
             WHERE other.owner_id=d.owner_id AND other.task_id=t.id
               AND other.state='waiting' AND other.id<>d.id)
           AND NOT EXISTS(SELECT 1 FROM ledger_work_fields w WHERE w.owner_id=d.owner_id
             AND w.conversation_id=d.conversation_id AND (w.task_id=t.id OR w.goal_id=g.id)
             AND (json_extract(w.fields,'$.wait.kind')='conditions'
               OR json_extract(w.fields,'$.next_check.kind')='date'))
         ORDER BY t.id,d.id LIMIT 2",
    )
    .bind(&owner)
    .bind(conversation)
    .bind(source.id.to_string())
    .fetch_all(&mut **c)
    .await
    .map_err(unavailable)?;
    // Multiple ready successors need an explicit selection. Do not select
    // different work merely because an event or sweep examined it first.
    let candidate = match candidates.as_slice() {
        [candidate] => candidate,
        [] => {
            return Ok(Decision::NoSelection(
                GoalCompletionFinding::NoEligibleSuccessor,
            ))
        }
        _ => {
            return Ok(Decision::NoSelection(
                GoalCompletionFinding::AmbiguousSuccessors,
            ))
        }
    };
    if let Some(recovery) = recovery {
        if !recovery
            .still_authorized(c, &owner, conversation, source, candidate)
            .await?
        {
            return Ok(Decision::Reconciled);
        }
    }
    let Candidate {
        target,
        dependency,
        goal,
        goal_revision,
        target_revision,
    } = candidate;
    let target = LedgerTaskId(Uuid::parse_str(target).map_err(unavailable)?);
    let Some(run) = caller.run() else {
        return Ok(Decision::Reconciled);
    };
    let goal_has_pending_follow_up: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_task_goal_links l
         JOIN ledger_tasks work ON work.owner_id=l.owner_id AND work.id=l.task_id
           AND work.lifecycle IN ('planned','active')
         JOIN ledger_system_continuations s ON s.owner_id=l.owner_id AND s.task_id=l.task_id
         JOIN ledger_events e ON e.owner_id=s.owner_id AND e.conversation_id=s.conversation_id
           AND e.entity='continuation' AND e.entity_id=s.id AND e.event=?3
         LEFT JOIN ledger_continuations k ON k.owner_id=s.owner_id AND k.id=s.id
         LEFT JOIN production_runs r ON r.owner_id=k.owner_id AND r.id=k.run_id
         WHERE l.owner_id=?1 AND l.goal_id=?2 AND (
           s.state='scheduled' OR (s.state='admitted' AND (
             k.state IN ('pending','queued') OR r.state IN ('starting','running','awaiting_acceptance')))))",
    )
    .bind(&owner)
    .bind(goal)
    .bind(MARKER)
    .fetch_one(&mut **c)
    .await
    .map_err(unavailable)?;
    if goal_has_pending_follow_up {
        return Ok(Decision::Deferred);
    }
    let already_caused: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_system_continuations
         WHERE owner_id=? AND created_run_id=? AND cause='dependency_satisfied'",
    )
    .bind(&owner)
    .bind(run.to_string())
    .fetch_one(&mut **c)
    .await
    .map_err(unavailable)?;
    if already_caused >= i64::from(LEDGER_SYSTEM_PER_RUN_MAX)
        || super::system_limits::limits_in(c, &owner, conversation)
            .await?
            .0
            .disabled()
    {
        return Ok(Decision::Reconciled);
    }
    if !super::command::blockers(c, &owner, target, None)
        .await?
        .is_empty()
    {
        return Ok(Decision::Deferred);
    }
    let command_id = format!("t32:{}:{goal}:{target_revision}", completed.event_sequence);
    let envelope = LedgerCommandEnvelope {
        command_id: command_id.clone(),
        command: LedgerCommand::DependencySatisfy(DependencySatisfy {
            task_id: target,
            dependency_key: dependency.clone(),
            reason: format!("Recorded upstream task {} completed.", source.short_ref),
            evidence: vec![Evidence {
                kind: EvidenceKind::Receipt,
                reference: format!("ledger-event:{}", completed.event_sequence),
                sha256: None,
                validation: "Core committed the exact upstream task completion.".into(),
            }],
        }),
    };
    let receipt = ledger_apply(c, caller, &envelope).await?;
    if let Some(continuation) = receipt.system_continuation {
        Log {
            owner: &owner,
            actor: LedgerActor::System,
            channel: LedgerChannel::System,
            command_id: &command_id,
            now: now_ms(),
        }
        .append(
            c,
            conversation,
            "continuation",
            &continuation.id.to_string(),
            *goal_revision,
            MARKER,
        )
        .await?;
    }
    Ok(Decision::Reconciled)
}

pub(super) enum Admission {
    Ordinary,
    Eligible,
    Disabled,
    Stale,
}

pub(super) async fn admission(
    c: &mut Conn,
    owner: &str,
    due: &super::system_admit::Due,
    enabled: bool,
) -> Result<Admission> {
    let marker: Option<(String, i64)> = sqlx::query_as(
        "SELECT command_id,entity_revision FROM ledger_events
         WHERE owner_id=? AND conversation_id=? AND entity='continuation'
           AND entity_id=? AND event=?",
    )
    .bind(owner)
    .bind(due.conversation.to_string())
    .bind(&due.id)
    .bind(MARKER)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let Some((key, goal_revision)) = marker else {
        return Ok(Admission::Ordinary);
    };
    if !enabled {
        return Ok(Admission::Disabled);
    }
    let keys: Vec<&str> = key.split(':').collect();
    let ["t32", source_event, goal, target_revision] = keys.as_slice() else {
        return Err(ResourceError::Unavailable);
    };
    let source_event = source_event.parse::<i64>().map_err(unavailable)?;
    let target_revision = target_revision.parse::<i64>().map_err(unavailable)?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_dependencies d
         JOIN ledger_tasks t ON t.id=d.task_id AND t.owner_id=d.owner_id
           AND t.conversation_id=d.conversation_id
         JOIN ledger_task_goal_links b ON b.task_id=t.id AND b.owner_id=t.owner_id
           AND b.set_by='owner'
         JOIN ledger_task_goal_links a ON a.task_id=d.upstream_task_id AND a.owner_id=d.owner_id
           AND a.goal_id=b.goal_id AND a.set_by='owner'
         JOIN ledger_goals g ON g.id=b.goal_id AND g.owner_id=b.owner_id
           AND g.conversation_id=t.conversation_id
         JOIN ledger_goal_settings settings ON settings.owner_id=g.owner_id
           AND settings.conversation_id=g.conversation_id
         JOIN ledger_events e ON e.owner_id=d.owner_id AND e.conversation_id=d.conversation_id
           AND e.entity='task' AND e.entity_id=d.upstream_task_id AND e.event='task.completed'
         WHERE d.owner_id=?1 AND d.id=?2 AND d.state='satisfied' AND e.sequence=?3
           AND e.entity_revision=d.satisfied_version AND g.id=?4 AND g.revision=?5
           AND t.revision=?6 AND g.source_failure IS NULL
           AND json_extract(g.state,'$.status')='active' AND json_array_length(g.state,'$.blockers')=0
           AND NOT EXISTS(SELECT 1 FROM ledger_dependencies w WHERE w.owner_id=d.owner_id
               AND w.task_id=t.id AND w.state='waiting')
           AND NOT EXISTS(SELECT 1 FROM ledger_work_fields w WHERE w.owner_id=d.owner_id
               AND w.conversation_id=d.conversation_id AND (w.task_id=t.id OR w.goal_id=g.id)
               AND (json_extract(w.fields,'$.wait.kind')='conditions'
                 OR json_extract(w.fields,'$.next_check.kind')='date')))",
    )
    .bind(owner)
    .bind(&due.dependency)
    .bind(source_event)
    .bind(goal)
    .bind(goal_revision)
    .bind(target_revision)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    Ok(
        if current
            && super::command::blockers(c, owner, due.task, None)
                .await?
                .is_empty()
        {
            Admission::Eligible
        } else {
            Admission::Stale
        },
    )
}
