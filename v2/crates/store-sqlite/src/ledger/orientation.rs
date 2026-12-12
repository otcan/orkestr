//! Capture current work under the dispatch transaction and its established scope.
//! No mutation, new grant, task selection by prose, or owner-wide query occurs.
use super::*;
use orkestr_v2_contracts::runtime::Role;

const TASK_METADATA_LIMIT: usize = 8;

pub(crate) async fn capture(
    c: &mut Conn,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: Uuid,
    input: Uuid,
    role: Role,
    read_only: bool,
) -> AgentWorkContext {
    let mut context = AgentWorkContext {
        schema_version: 1,
        conversation_id: conversation.0,
        run_id: run,
        input_message_id: input,
        sampled_ms: now_ms(),
        read_only,
        state: WorkContextState::Unavailable,
        current_task_ids: Vec::new(),
        snapshot: None,
        task_work: Vec::new(),
        dependencies: None,
        task_work_truncated: false,
    };
    // A Worker gets its verified assignment in worker_task_input_in. Its
    // parent's entire task list is not part of that delegation's authority.
    if role == Role::Worker {
        context.state = WorkContextState::DelegatedScope;
        return context;
    }
    let owner = owner.to_string();
    match enrolled(c, &owner, &conversation.to_string()).await {
        Ok(false) => {
            context.state = WorkContextState::NotEnrolled;
            return context;
        }
        Err(_) => return context,
        Ok(true) => {}
    }
    // A failed optional context read does not fail or repeat the user input.
    // It is explicitly unavailable rather than an invented empty ledger.
    if let Ok((snapshot, current, work, dependencies)) =
        read(c, &owner, conversation, run, input, context.sampled_ms).await
    {
        context.state = WorkContextState::Available;
        context.task_work_truncated = snapshot.tasks.len() > work.len();
        context.current_task_ids = current;
        context.snapshot = Some(snapshot);
        context.task_work = work;
        context.dependencies = Some(dependencies);
    }
    context
}

async fn read(
    c: &mut Conn,
    owner: &str,
    conversation: &ConversationId,
    run: Uuid,
    input: Uuid,
    now: i64,
) -> Result<(
    LedgerAgentSnapshot,
    Vec<LedgerTaskId>,
    Vec<TaskWorkContext>,
    WorkDependencies,
)> {
    let mut snapshot =
        super::agent_snapshot::read(c, owner, conversation, Some(run), Some(input), now).await?;
    let selected: Vec<String> = sqlx::query_scalar(
        "SELECT t.id FROM ledger_tasks t WHERE t.owner_id=?1 AND t.conversation_id=?2
         AND t.lifecycle NOT IN ('completed','cancelled') AND (
           EXISTS(SELECT 1 FROM ledger_task_message_links l
             WHERE l.owner_id=t.owner_id AND l.task_id=t.id AND l.message_id=?3)
           OR EXISTS(SELECT 1 FROM ledger_task_runs r
             WHERE r.owner_id=t.owner_id AND r.task_id=t.id AND r.run_id=?4)
           OR EXISTS(SELECT 1 FROM ledger_continuations k
             WHERE k.owner_id=t.owner_id AND k.task_id=t.id
               AND (k.message_id=?3 OR k.run_id=?4)))
         ORDER BY t.priority DESC,t.number LIMIT ?5",
    )
    .bind(owner)
    .bind(conversation.to_string())
    .bind(input.to_string())
    .bind(run.to_string())
    .bind(i64::from(LEDGER_PAGE_MAX))
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let selected = selected
        .iter()
        .map(|id| Uuid::parse_str(id).map(LedgerTaskId).map_err(unavailable))
        .collect::<Result<Vec<_>>>()?;
    // The canonical first page can be full of unrelated higher-priority work.
    // Keep explicitly assigned work visible without widening the scope or page.
    for id in selected.iter().take(TASK_METADATA_LIMIT) {
        if !snapshot.tasks.iter().any(|task| task.id == *id) {
            snapshot
                .tasks
                .push(super::rows::load_task(c, owner, id.0).await?);
        }
    }
    // Preserve canonical priority order within each group. No unlinked task
    // is silently declared to be the task the agent is currently serving.
    snapshot
        .tasks
        .sort_by_key(|task| !selected.contains(&task.id));
    snapshot.tasks.truncate(LEDGER_PAGE_MAX as usize);
    let mut work = Vec::new();
    for task in snapshot.tasks.iter().take(TASK_METADATA_LIMIT) {
        let subject = WorkSubject::Task { id: task.id };
        work.push(TaskWorkContext {
            task_id: task.id,
            goal_id: goal_for_task(c, owner, &task.id.to_string()).await?,
            fields: super::work::summary_fields(c, owner, subject).await?,
            last_verified_progress: super::work::progress_on_subject(c, owner, subject, true)
                .await?,
        });
    }
    let selected_goals: Vec<_> = work
        .iter()
        .filter(|task| selected.contains(&task.task_id))
        .filter_map(|task| task.goal_id)
        .collect();
    snapshot
        .goals
        .sort_by_key(|goal| !selected_goals.contains(&goal.id));
    snapshot
        .requests
        .sort_by_key(|request| !request.task_id.is_some_and(|id| selected.contains(&id)));
    let dependencies =
        super::work::thread_dependencies(c, owner, &conversation.to_string(), now).await?;
    Ok((snapshot, selected, work, dependencies))
}

#[cfg(test)]
mod tests;
