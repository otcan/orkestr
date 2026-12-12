//! Compact, conversation-scoped work facts for dispatch and agent refresh.
use super::*;
use serde_json::json;

const CONTEXT_ROWS: i64 = 3;

pub(crate) async fn read(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    run: Uuid,
    input: Uuid,
    observed_ms: i64,
) -> Result<serde_json::Value> {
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
    let task_rows = sqlx::query(&format!(
        "{} WHERE t.owner_id=? AND t.conversation_id=?
         AND (t.id=? OR t.lifecycle NOT IN ('completed','cancelled'))
         ORDER BY t.id IS ? DESC, t.priority DESC, t.number LIMIT ?",
        rows::TASK_SELECT,
    ))
    .bind(owner)
    .bind(conversation)
    .bind(current)
    .bind(current)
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
        tasks.push(json!({
            "goal_id": goal_id, "dependencies": dependencies, "reconciliation": repair,
            "id": task.id, "ref": task.short_ref, "revision": task.revision,
            "title": compact(&task.title, 140), "acceptance": compact(&task.acceptance, 240),
            "lifecycle": task.lifecycle, "control": task.control, "paused_until_ms": task.paused_until_ms,
            "next_step": bounded(task.next_step.as_deref(), 200), "next_check_ms": task.next_check_ms,
            "work": work_json(fields), "verified_result": progress_json(progress),
        }));
    }
    let goals = goals::list(c, owner, conversation, observed_ms).await?;
    let selected = match current {
        Some(id) => task_links::goal_for_task(c, owner, id).await?,
        None => None,
    };
    let mut ordered_goals = goals.goals;
    // Keep an explicitly linked goal in the first page even when it is below other priorities.
    ordered_goals.sort_by_key(|goal| Some(goal.id) != selected);
    let goal_summaries: Vec<_> = ordered_goals
        .iter()
        .take(CONTEXT_ROWS as usize)
        .map(|goal| {
            let next_step = match &goal.recorded {
                Some(recorded) => recorded.next_step.as_deref(),
                None => goal.state.next_recommendation.as_deref(),
            };
            json!({
                "id": goal.id, "title": compact(&goal.state.title, 140), "revision": goal.revision,
                "status": goal.state.status, "done_when": bounded(goal.state.objective.as_deref(), 240),
                "next_step": bounded(next_step, 200), "work": work_json(goal.work_fields.clone()),
                "verified_result": progress_json(goal.last_verified_progress.clone()),
            })
        })
        .collect();
    let request_rows = sqlx::query(
        "SELECT * FROM ledger_requests WHERE owner_id=? AND conversation_id=?
         AND state IN ('open','response_received') AND (expires_ms IS NULL OR expires_ms>?)
         ORDER BY (task_id = ?) IS TRUE DESC, blocking DESC, number DESC LIMIT ?",
    )
    .bind(owner)
    .bind(conversation)
    .bind(observed_ms)
    .bind(current)
    .bind(CONTEXT_ROWS + 1)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let mut requests = Vec::new();
    for row in request_rows.iter().take(CONTEXT_ROWS as usize) {
        let request = rows::request(row)?;
        requests.push(json!({
            "id": request.id, "ref": request.short_ref, "task_id": request.task_id,
            "blocking": request.blocking, "state": request.state, "kind": request.kind,
            "revision": request.revision, "question": compact(&request.question, 240),
            "after_answer": compact(&request.after_answer, 160),
        }));
    }
    Ok(json!({
        "version": 1, "state": "available", "scope": "current_conversation",
        "conversation_id": conversation, "run_id": run, "input_message_id": input,
        "role": "deep", "authority": "existing scoped task-ledger grant required", "observed_ms": observed_ms, "snapshot_sequence": event_sequence(c, owner).await?,
        "current_task_id": current, "current_task_ambiguous": linked.len() > 1,
        "selected_goal_id": selected, "goals_enabled": goals.goals_enabled,
        "tasks": tasks, "goals": goal_summaries, "requests": requests,
        "unpublished_questions": staged_question::awaiting_publication(c, owner, conversation).await?,
        "more_rows": task_rows.len() > CONTEXT_ROWS as usize
            || goals.total > CONTEXT_ROWS as u64 || request_rows.len() > CONTEXT_ROWS as usize,
        "refresh": "scoped task-ledger tool: snapshot --json",
    }))
}

async fn open_dependencies(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
) -> Result<serde_json::Value> {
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
            Ok(json!({
                "kind": item.kind, "condition": compact(&item.description, 160),
                "until_ms": item.until_ms, "upstream_task_id": item.upstream_task_id,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"waiting": waits, "more": rows.len() > CONTEXT_ROWS as usize}))
}

fn work_json(fields: WorkFields) -> serde_json::Value {
    // IDs and times remain exact; free text in these fields is optional detail.
    let mut value = serde_json::to_value(fields).expect("work fields are serializable");
    shorten(&mut value);
    value
}

fn shorten(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => fields.values_mut().for_each(shorten),
        serde_json::Value::Array(items) => items.iter_mut().for_each(shorten),
        serde_json::Value::String(text) => *text = compact(text, 200),
        _ => {}
    }
}

fn progress_json(progress: Option<ProgressMark>) -> serde_json::Value {
    progress.map_or(serde_json::Value::Null, |mark| {
        json!({
            "summary": compact(&mark.summary, 240),
            "occurred_ms": mark.occurred_ms,
            "evidence_id": mark.evidence.id,
            "progress_kind": mark.progress_kind,
            "evidence_kind": mark.evidence.evidence.kind,
            "evidence_source": mark.evidence.evidence.source_id,
        })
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

pub(super) fn unavailable_state(conversation: Uuid, run: Uuid, input: Uuid) -> serde_json::Value {
    json!({
        "version": 1, "state": "unavailable", "role": "deep",
        "conversation_id": conversation, "run_id": run, "input_message_id": input,
        "refresh": "scoped task-ledger tool: snapshot --json",
    })
}

pub(crate) async fn for_provider(
    c: &mut Conn,
    provider: &orkestr_v2_application::runtime::ProviderAdmission,
    input: Uuid,
) -> serde_json::Value {
    let run = &provider.run;
    read(
        c,
        &run.owner_id.to_string(),
        &run.conversation_id.to_string(),
        run.run_id.0,
        input,
        now_ms(),
    )
    .await
    .unwrap_or_else(|_| unavailable_state(run.conversation_id.0, run.run_id.0, input))
}
