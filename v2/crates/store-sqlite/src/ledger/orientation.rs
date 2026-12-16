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
    // Native orientation has the same scope as the upstream scoped read:
    // primary Deep only, with an active conversation ledger grant. Read-only
    // turns retain their role note without receiving the ledger's contents.
    if role != Role::Deep || read_only {
        return context;
    }
    let owner_key = owner.to_string();
    match enrolled(c, &owner_key, &conversation.to_string()).await {
        Ok(false) => {
            context.state = WorkContextState::NotEnrolled;
            return context;
        }
        Err(_) => return context,
        Ok(true) => {}
    }
    if !crate::production_runtime::agent_has_ledger_read(c, owner, conversation)
        .await
        .unwrap_or(false)
    {
        return context;
    }
    // A failed optional context read does not fail or repeat the user input.
    // It is explicitly unavailable rather than an invented empty ledger.
    if let Ok((snapshot, current, work, dependencies)) =
        read(c, &owner_key, conversation, run, input, context.sampled_ms).await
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

/// Compatibility view for callers of the upstream capability getter. Both
/// views derive from the same captured typed facts; there is one native prompt.
pub(crate) fn current_work(context: &AgentWorkContext) -> Option<serde_json::Value> {
    let current = context.snapshot.as_ref()?.current_work.as_ref()?;
    let mut data = serde_json::to_value(current).ok()?;
    data["role"] = "deep".into();
    data["scope"] = "current_conversation".into();
    data["authority"] = "Requires the active scoped ledger grant".into();
    data["refresh"] = "scoped task-ledger tool: snapshot --json".into();
    Some(data)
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
    let selected: Vec<LedgerTaskId> = snapshot
        .current_work
        .as_ref()
        .and_then(|work| work.current_task_id)
        .into_iter()
        .collect();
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
    let dependencies = super::work::thread_dependencies(
        c,
        owner,
        &conversation.to_string(),
        now,
        super::work::DependencyReadScope::Agent,
    )
    .await?;
    Ok((snapshot, selected, work, dependencies))
}

#[cfg(test)]
mod tests;
