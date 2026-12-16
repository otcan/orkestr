//! Compact, conversation-scoped work facts for dispatch and agent refresh.
use super::work_contract::attention::VISIBLE_REQUEST;
use super::*;

const CONTEXT_ROWS: i64 = 3;

pub(crate) async fn read(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    run: Uuid,
    input: Uuid,
    observed_ms: i64,
) -> Result<CurrentWork> {
    read_focused(c, owner, conversation, run, input, observed_ms, None).await
}

async fn read_focused(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    run: Uuid,
    input: Uuid,
    observed_ms: i64,
    focus: Option<CurrentWorkFocus>,
) -> Result<CurrentWork> {
    let conversation_id = conversation.parse().map_err(unavailable)?;
    // Both scoped refresh and snapshots use this projector. The current
    // scope may be a steer; disposition identity stays with the original run.
    let run_input: String = sqlx::query_scalar(
        "SELECT message_id FROM production_runs WHERE owner_id=? AND conversation_id=? AND id=?",
    )
    .bind(owner)
    .bind(conversation)
    .bind(run.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let source = input.to_string();
    let linked: Vec<String> = sqlx::query_scalar(
        "SELECT t.id FROM ledger_tasks t
         WHERE t.owner_id=? AND t.conversation_id=?
           AND (EXISTS(SELECT 1 FROM ledger_task_message_links m
                        WHERE m.owner_id=t.owner_id AND m.task_id=t.id AND m.message_id=?)
             OR EXISTS(SELECT 1 FROM ledger_continuations m
                        WHERE m.owner_id=t.owner_id AND m.task_id=t.id AND m.message_id=?)
             OR EXISTS(SELECT 1 FROM ledger_system_continuations m
                        WHERE m.owner_id=t.owner_id AND m.task_id=t.id AND m.message_id=?))
         ORDER BY t.number LIMIT 2",
    )
    .bind(owner)
    .bind(conversation)
    .bind(&source)
    .bind(&source)
    .bind(&source)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    // A steer can scope a separate task, but cannot implicitly overwrite
    // a task already in progress. Fall back only to a recorded association
    // for the original input of this exact run.
    let linked = if linked.is_empty() {
        sqlx::query_scalar(
            "SELECT t.id FROM production_runs r JOIN ledger_tasks t
                 ON t.owner_id=r.owner_id AND t.conversation_id=r.conversation_id
             WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND r.message_id<>?
               AND (EXISTS(SELECT 1 FROM ledger_task_runs tr
                          WHERE tr.owner_id=t.owner_id AND tr.task_id=t.id AND tr.run_id=r.id)
                 OR EXISTS(SELECT 1 FROM ledger_task_message_links m
                          WHERE m.owner_id=t.owner_id AND m.task_id=t.id AND m.message_id=r.message_id))
             ORDER BY t.number LIMIT 2",
        )
        .bind(run.to_string())
        .bind(owner)
        .bind(conversation)
        .bind(&source)
        .fetch_all(&mut *c)
        .await
        .map_err(unavailable)?
    } else {
        linked
    };
    let current = match linked.as_slice() {
        [one] => Some(one.as_str()),
        _ => None,
    };
    let task_focus = match focus {
        Some(CurrentWorkFocus::Task(id)) => Some(id.to_string()),
        _ => None,
    };
    let task_first = task_focus.as_deref().or(current);
    let task_rows = sqlx::query(&format!(
        "{} WHERE t.owner_id=? AND t.conversation_id=?
         AND (t.id=? OR t.lifecycle NOT IN ('completed','cancelled'))
         ORDER BY t.id IS ? DESC, t.priority DESC, t.number LIMIT ?",
        rows::TASK_SELECT,
    ))
    .bind(owner)
    .bind(conversation)
    .bind(task_first)
    .bind(task_first)
    .bind(CONTEXT_ROWS + 1)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let mut tasks = Vec::new();
    for row in task_rows.iter().take(CONTEXT_ROWS as usize) {
        let task = rows::task(row)?;
        let subject = WorkSubject::Task { id: task.id };
        let fields = work::summary_fields(c, owner, subject).await?;
        let progress = work::progress_on_subject(c, owner, subject, true).await?;
        let dependencies = open_dependencies(c, owner, task.id).await?;
        let repair = work_turn::repair(c, owner, &task.id.to_string(), observed_ms).await?;
        let goal_id = task_links::goal_for_task(c, owner, &task.id.to_string()).await?;
        tasks.push(CurrentWorkTask {
            id: task.id,
            short_ref: task.short_ref,
            revision: task.revision,
            title: compact(&task.title, 140),
            acceptance: compact(&task.acceptance, 240),
            lifecycle: task.lifecycle,
            control: task.control,
            paused_until_ms: task.paused_until_ms,
            next_step: bounded(task.next_step.as_deref(), 200),
            next_check_ms: task.next_check_ms,
            goal_id,
            authority_source: work_contract::authority_source(c, owner, task.id)
                .await?
                .filter(|source| Some(source.goal_id) == goal_id),
            dependencies,
            reconciliation: repair,
            work: fields,
            verified_result: progress_view(progress.as_ref()),
        });
    }
    let goals = goals::list(c, owner, conversation, observed_ms).await?;
    let selected = match current {
        Some(id) => task_links::goal_for_task(c, owner, id).await?,
        None => None,
    };
    let mut ordered_goals = goals.goals;
    let goal_first = match focus {
        Some(CurrentWorkFocus::Goal(id)) => Some(id),
        _ => selected,
    };
    ordered_goals.sort_by_key(|goal| Some(goal.id) != goal_first);
    let goal_summaries: Vec<_> = ordered_goals
        .iter()
        .take(CONTEXT_ROWS as usize)
        .map(|goal| {
            let next_step = match &goal.recorded {
                Some(recorded) => recorded.next_step.as_deref(),
                None => goal.state.next_recommendation.as_deref(),
            };
            CurrentWorkGoal {
                id: goal.id,
                title: compact(&goal.state.title, 140),
                revision: goal.revision,
                status: goal.state.status,
                done_when: bounded(goal.state.objective.as_deref(), 240),
                next_step: bounded(next_step, 200),
                work: goal.work_fields.clone(),
                verified_result: progress_view(goal.last_verified_progress.as_ref()),
                continuous: goal.continuous.clone(),
            }
        })
        .collect();
    let request_focus = match focus {
        Some(CurrentWorkFocus::Request(id)) => Some(id.to_string()),
        _ => None,
    };
    let request_rows = sqlx::query(&format!(
        "SELECT r.* FROM ledger_requests r WHERE r.owner_id=?1 AND r.conversation_id=?2
         AND (r.id=?3 OR (r.state IN ('open','response_received') AND (r.expires_ms IS NULL OR r.expires_ms>?4)
                         AND (r.state<>'open' OR {VISIBLE_REQUEST})))
         ORDER BY r.id IS ?3 DESC, (r.task_id = ?5) IS TRUE DESC, r.blocking DESC, r.number DESC LIMIT ?6"
    ))
    .bind(owner)
    .bind(conversation)
    .bind(request_focus)
    .bind(observed_ms)
    .bind(current)
    .bind(CONTEXT_ROWS + 1)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let mut requests = Vec::new();
    for row in request_rows.iter().take(CONTEXT_ROWS as usize) {
        let request = rows::request(row)?;
        let attention = work_contract::attention(c, owner, &request).await?;
        let source = request_source::source(c, &request, owner).await?;
        requests.push(CurrentWorkRequest {
            id: request.id,
            short_ref: request.short_ref,
            task_id: request.task_id,
            blocking: request.blocking,
            state: request.state,
            kind: request.kind,
            revision: request.revision,
            question: compact(&request.question, 240),
            after_answer: compact(&request.after_answer, 160),
            attention,
            delivery: Some(request.delivery),
            source,
        });
    }
    let focus_found = match focus {
        Some(CurrentWorkFocus::Task(id)) => tasks.first().is_some_and(|task| task.id == id),
        Some(CurrentWorkFocus::Goal(id)) => {
            goal_summaries.first().is_some_and(|goal| goal.id == id)
        }
        Some(CurrentWorkFocus::Request(id)) => {
            requests.first().is_some_and(|request| request.id == id)
        }
        None => true,
    };
    if !focus_found {
        return Err(ResourceError::NotFound);
    }
    let mut unassigned_work =
        unassigned_work::unresolved(c, owner, conversation, CONTEXT_ROWS + 1).await?;
    let unassigned_truncated = unassigned_work.len() > CONTEXT_ROWS as usize;
    unassigned_work.truncate(CONTEXT_ROWS as usize);
    Ok(CurrentWork {
        state: CurrentWorkState::Available,
        run_input_message_id: Some(run_input.parse().map_err(unavailable)?),
        observed_ms: Some(observed_ms),
        snapshot_sequence: Some(event_sequence(c, owner).await?),
        work_revision: Some(work_contract::revision(c, owner, conversation, run, input).await?),
        brief: work_contract::brief(c, owner, conversation).await?,
        current_task_id: current
            .map(|id| id.parse().map(LedgerTaskId))
            .transpose()
            .map_err(unavailable)?,
        current_task_ambiguous: linked.len() > 1,
        selected_goal_id: selected,
        goals_enabled: goals.goals_enabled,
        tasks,
        goals: goal_summaries,
        requests,
        unpublished_questions: staged_question::awaiting_publication(c, owner, conversation)
            .await?,
        unassigned_work,
        more_rows: task_rows.len() > CONTEXT_ROWS as usize
            || goals.total > CONTEXT_ROWS as u64
            || request_rows.len() > CONTEXT_ROWS as usize
            || unassigned_truncated,
        ..unavailable_state(conversation_id, run, input)
    })
}

async fn open_dependencies(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
) -> Result<CurrentWorkDependencies> {
    let rows = sqlx::query(
        "SELECT * FROM ledger_dependencies
         WHERE owner_id=? AND task_id=? AND state='waiting'
         ORDER BY created_ms, id LIMIT ?",
    )
    .bind(owner)
    .bind(task.to_string())
    .bind(CONTEXT_ROWS + 1)
    .fetch_all(c)
    .await
    .map_err(unavailable)?;
    let waits = rows
        .iter()
        .take(CONTEXT_ROWS as usize)
        .map(|row| {
            let item = rows::dependency(row)?;
            Ok(CurrentWorkDependency {
                kind: item.kind,
                condition: compact(&item.description, 160),
                until_ms: item.until_ms,
                upstream_task_id: item.upstream_task_id,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(CurrentWorkDependencies {
        waiting: waits,
        more: rows.len() > CONTEXT_ROWS as usize,
    })
}

fn progress_view(progress: Option<&ProgressMark>) -> Option<CurrentWorkProgress> {
    progress.map(|mark| CurrentWorkProgress {
        summary: compact(&mark.summary, 240),
        occurred_ms: mark.occurred_ms,
        evidence_id: mark.evidence.id,
        progress_kind: mark.progress_kind,
        evidence_kind: mark.evidence.evidence.kind,
        evidence_source: mark.evidence.evidence.source_id.clone(),
    })
}

fn bounded(value: Option<&str>, limit: usize) -> Option<String> {
    value.map(|value| compact(value, limit))
}

fn compact(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_owned();
    }
    format!(
        "{}…",
        &value[..value.floor_char_boundary(limit - '…'.len_utf8())]
    )
}

pub(super) fn unavailable_state(conversation: Uuid, run: Uuid, input: Uuid) -> CurrentWork {
    CurrentWork {
        version: 1,
        state: CurrentWorkState::Unavailable,
        conversation_id: conversation,
        run_id: run,
        input_message_id: input,
        run_input_message_id: None,
        observed_ms: None,
        snapshot_sequence: None,
        work_revision: None,
        brief: None,
        current_task_id: None,
        current_task_ambiguous: false,
        selected_goal_id: None,
        goals_enabled: false,
        tasks: vec![],
        goals: vec![],
        requests: vec![],
        unpublished_questions: vec![],
        unassigned_work: vec![],
        more_rows: false,
    }
}

impl Store {
    /// The same current-work projection used by native dispatch and snapshot.
    pub async fn ledger_agent_work(
        &self,
        grant: &str,
        conversation: &ConversationId,
        focus: Option<CurrentWorkFocus>,
    ) -> Result<CurrentWork> {
        let (mut tx, caller) = self.ledger_agent_scope(grant, conversation, false).await?;
        let Caller::Agent {
            owner,
            run_id,
            input,
            ..
        } = caller
        else {
            return Err(ResourceError::Unauthorized);
        };
        let owner = owner.to_string();
        let here = conversation.to_string();
        if !enrolled(&mut tx, &owner, &here).await? {
            return Err(ResourceError::Conflict("ledger_not_enrolled"));
        }
        let source = refresh_scope(&mut tx, &owner, &here, run_id, input).await?;
        let work = read_focused(&mut tx, &owner, &here, run_id, source, now_ms(), focus).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(work)
    }
}

/// The provider must have acknowledged the steer before a refresh follows
/// it. This is projection context only; the original run input still binds
/// authenticated ledger commands and replies.
pub(super) async fn refresh_scope(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    run: Uuid,
    original: Uuid,
) -> Result<Uuid> {
    let source: Option<String> = sqlx::query_scalar(
        "SELECT message_id FROM production_steering
         WHERE owner_id=? AND conversation_id=? AND run_id=? AND state='acknowledged'
         ORDER BY scope_sequence DESC LIMIT 1",
    )
    .bind(owner)
    .bind(conversation)
    .bind(run.to_string())
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    source
        .map(|source| source.parse())
        .transpose()
        .map_err(unavailable)
        .map(|latest| latest.unwrap_or(original))
}
