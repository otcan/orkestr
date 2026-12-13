//! A goal iteration never creates a task or authority. Its only dispatch
//! path is the same durable wait and admission gate used by ledger tasks.
use super::command::{check_revision, Ctx};
use super::rows::{load_request, load_task};
use super::*;
use sqlx::FromRow;

const UNAVAILABLE: ResourceError = ResourceError::Conflict("ledger_goal_iteration_unavailable");
const BUSY: ResourceError = ResourceError::Conflict("ledger_goal_iteration_busy");
const EXHAUSTED: ResourceError = ResourceError::Conflict("ledger_goal_iteration_budget");

#[derive(FromRow)]
struct Settings {
    task_id: String,
    max_dispatches: u16,
    dispatches: u16,
    revision: i64,
}

async fn settings(c: &mut Conn, goal: LedgerGoalId) -> Result<Option<Settings>> {
    sqlx::query_as("SELECT task_id,max_dispatches,dispatches,revision FROM ledger_goal_iteration_settings WHERE goal_id=?")
        .bind(goal.to_string()).fetch_optional(c).await.map_err(unavailable)
}

async fn goal_revision(
    c: &mut Conn,
    owner: &str,
    task: &LedgerTask,
    goal: LedgerGoalId,
    must_be_active: bool,
) -> Result<i64> {
    let conversation = task.conversation_id.to_string();
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT g.revision,g.state FROM ledger_goals g JOIN ledger_task_goal_links l
         ON l.goal_id=g.id AND l.owner_id=g.owner_id
         WHERE g.id=? AND g.owner_id=? AND g.conversation_id=? AND l.task_id=?",
    )
    .bind(goal.to_string())
    .bind(owner)
    .bind(&conversation)
    .bind(task.id.to_string())
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let (revision, state) = row.ok_or(ResourceError::NotFound)?;
    let state: GoalState = serde_json::from_str(&state).map_err(unavailable)?;
    if must_be_active && (!state.owner_authored || state.status != GoalStatus::Active) {
        return Err(UNAVAILABLE);
    }
    Ok(revision)
}

fn open(task: &LedgerTask) -> bool {
    task.lifecycle == TaskLifecycle::Active && task.control == TaskControl::Enabled
}

pub(super) async fn configure(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &GoalIterationConfigure,
) -> Result<LedgerReceipt> {
    let task = load_task(c, &ctx.owner, cmd.task_id.0).await?;
    let conversation = task.conversation_id.to_string();
    if cmd.max_dispatches > 0 && (!open(&task) || !goals::enabled(c, &ctx.owner, &conversation).await?) {
        return Err(UNAVAILABLE);
    }
    let revision = goal_revision(c, &ctx.owner, &task, cmd.goal_id, cmd.max_dispatches > 0).await?;
    check_revision(Some(cmd.expected_goal_revision), revision)?;
    check_revision(Some(cmd.expected_task_revision), task.revision)?;
    let changed = sqlx::query(
        "INSERT INTO ledger_goal_iteration_settings(goal_id,task_id,max_dispatches) VALUES(?,?,?)
         ON CONFLICT(goal_id) DO UPDATE SET task_id=excluded.task_id,
           max_dispatches=excluded.max_dispatches, revision=revision+1
         WHERE task_id<>excluded.task_id OR max_dispatches<>excluded.max_dispatches",
    )
    .bind(cmd.goal_id.to_string())
    .bind(task.id.to_string())
    .bind(cmd.max_dispatches)
    .execute(&mut *c)
    .await
    .map_err(unavailable)?
    .rows_affected() != 0;
    let mut receipt = ctx.receipt("goal.iteration.configure");
    receipt.applied = changed;
    receipt.goal = Some(GoalRef { id: cmd.goal_id, revision });
    Ok(receipt)
}

async fn ready(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    goal: LedgerGoalId,
    goal_rev: i64,
    task_rev: i64,
) -> Result<Settings> {
    goals::check_enabled(c, ctx).await?;
    if !open(task) {
        return Err(UNAVAILABLE);
    }
    check_revision(Some(task_rev), task.revision)?;
    check_revision(Some(goal_rev), goal_revision(c, &ctx.owner, task, goal, true).await?)?;
    settings(c, goal)
        .await?
        .filter(|s| s.max_dispatches > 0 && s.task_id == task.id.to_string())
        .ok_or(UNAVAILABLE)
}

async fn verify_source(c: &mut Conn, ctx: &Ctx<'_>, task: &LedgerTask, source: &GoalEvent) -> Result<()> {
    let success = source.event_kind == GoalEventKind::Completed;
    let verified: bool = if let Some(tool) = &source.tool_ref {
        if ctx.caller.run() != Some(source.run_id) {
            return Err(ResourceError::Conflict("ledger_goal_tool_run_mismatch"));
        }
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM worker_tool_results WHERE delegation_id=?
             AND parent_run_id=? AND state='delivered' AND success=?)",
        )
        .bind(tool)
        .bind(source.run_id.to_string())
        .bind(success)
        .fetch_one(c).await.map_err(unavailable)?
    } else {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM production_runs r JOIN ledger_task_runs l
             ON l.run_id=r.id AND l.owner_id=r.owner_id
             WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND l.task_id=? AND r.state=?)",
        )
        .bind(source.run_id.to_string())
        .bind(&ctx.owner)
        .bind(task.conversation_id.to_string())
        .bind(task.id.to_string())
        .bind(if success { "succeeded" } else { "failed" })
        .fetch_one(c).await.map_err(unavailable)?
    };
    if !verified {
        return Err(ResourceError::Conflict("ledger_goal_iteration_source_unverified"));
    }
    Ok(())
}

#[derive(FromRow)]
struct IterationRow {
    id: String,
    settings_revision: i64,
    result: String,
    recorded_ms: i64,
    decision: Option<String>,
    recovery_id: Option<String>,
    continuation_id: Option<String>,
}

impl IterationRow {
    fn result(&self) -> Result<GoalIterationResult> {
        serde_json::from_str(&self.result).map_err(unavailable)
    }
}

async fn check_slot(c: &mut Conn, task: LedgerTaskId, replacing: Option<&str>) -> Result<()> {
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_system_continuations
         WHERE task_id=? AND state='scheduled' AND id<>coalesce(?,''))",
    )
    .bind(task.to_string())
    .bind(replacing)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    if busy { Err(BUSY) } else { Ok(()) }
}

async fn schedule(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: LedgerTaskId,
    until_ms: i64,
    timezone: &str,
    reason: &str,
) -> Result<SystemContinuationRef> {
    let receipt = wait::task_wait(c, ctx, &TaskWait {
        task_id: task,
        until_ms,
        timezone: timezone.into(),
        reason: reason.into(),
    }).await?;
    receipt.system_continuation.ok_or(ResourceError::Unavailable)
}

pub(super) async fn record(c: &mut Conn, ctx: &Ctx<'_>, cmd: &GoalIterationResult) -> Result<LedgerReceipt> {
    let task = wait::own_task(c, ctx, cmd.task_id).await?;
    let goal = cmd.source.goal_id;
    let policy = ready(c, ctx, &task, goal, cmd.expected_goal_revision, cmd.expected_task_revision).await?;
    let source_key = format!("{}:{}", cmd.source.run_id, cmd.source.tool_ref.as_deref().unwrap_or(""));
    let result = serde_json::to_string(cmd).map_err(unavailable)?;
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT result FROM ledger_goal_iterations WHERE goal_id=? AND source_key=?",
    )
    .bind(goal.to_string()).bind(&source_key).fetch_optional(&mut *c).await.map_err(unavailable)?;
    let mut receipt = ctx.receipt("goal.iteration.result");
    if let Some(previous) = previous {
        return if previous == result { Ok(receipt) } else { Err(ResourceError::Conflict("ledger_goal_iteration_source_conflict")) };
    }
    verify_source(c, ctx, &task, &cmd.source).await?;
    // A changed owner policy or goal/task revision invalidates old decisions.
    // Preserve superseded evidence; it stays readable in iteration history.
    sqlx::query(
        "UPDATE ledger_goal_iterations SET decision='null'
         WHERE goal_id=? AND decision IS NULL AND (settings_revision<>?
           OR json_extract(result,'$.expected_goal_revision')<>?
           OR json_extract(result,'$.expected_task_revision')<>?)",
    ).bind(goal.to_string()).bind(policy.revision).bind(cmd.expected_goal_revision)
     .bind(cmd.expected_task_revision).execute(&mut *c).await.map_err(unavailable)?;
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_goal_iterations WHERE goal_id=? AND decision IS NULL)",
    ).bind(goal.to_string()).fetch_one(&mut *c).await.map_err(unavailable)?;
    if pending {
        return Err(BUSY);
    }
    let id = Uuid::new_v4();
    let recovery = if policy.dispatches < policy.max_dispatches {
        check_slot(c, task.id, None).await?;
        Some(schedule(c, ctx, task.id, ctx.now + 60_000, "UTC",
            "Review the recorded goal result and decide its next increment. Do not replay the result.").await?)
    } else {
        None
    };
    sqlx::query(
        "INSERT INTO ledger_goal_iterations(id,goal_id,settings_revision,source_key,result,recorded_ms,recovery_id)
         VALUES(?,?,?,?,?,?,?)",
    ).bind(id.to_string()).bind(goal.to_string()).bind(policy.revision).bind(source_key)
     .bind(result).bind(ctx.now).bind(recovery.as_ref().map(|r| r.id.to_string()))
     .execute(&mut *c).await.map_err(unavailable)?;
    receipt.applied = true;
    receipt.goal = Some(GoalRef { id: goal, revision: cmd.expected_goal_revision });
    receipt.system_continuation = recovery;
    receipt.note = Some(id.to_string());
    Ok(receipt)
}

async fn stop_recovery(c: &mut Conn, ctx: &Ctx<'_>, task: &LedgerTask, id: Option<&str>) -> Result<()> {
    if let Some(id) = id {
        let own_wait: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ledger_system_continuations WHERE id=? AND state='scheduled')",
        ).bind(id).fetch_one(&mut *c).await.map_err(unavailable)?;
        if own_wait {
            wait::replace_scheduled(c, &ctx.log(), task, SystemClosed::Replaced, Some(SystemCause::WaitElapsed)).await?;
        }
    }
    Ok(())
}

pub(super) async fn decide(c: &mut Conn, ctx: &Ctx<'_>, cmd: &GoalIterationDecide) -> Result<LedgerReceipt> {
    let row: IterationRow = sqlx::query_as("SELECT * FROM ledger_goal_iterations WHERE id=? AND goal_id=?")
        .bind(cmd.iteration_id.to_string()).bind(cmd.goal_id.to_string())
        .fetch_optional(&mut *c).await.map_err(unavailable)?.ok_or(ResourceError::NotFound)?;
    let result = row.result()?;
    let task = load_task(c, &ctx.owner, result.task_id.0).await?;
    ctx.enter(c, &task.conversation_id.to_string()).await?;
    let decision = serde_json::to_string(cmd).map_err(unavailable)?;
    let mut receipt = ctx.receipt("goal.iteration.decide");
    if let Some(previous) = row.decision {
        return if previous == decision { Ok(receipt) } else { Err(BUSY) };
    }
    if !matches!(cmd.decision, GoalIterationDecision::Complete { .. }) {
        check_revision(Some(result.expected_task_revision), cmd.expected_task_revision)?;
        check_revision(Some(result.expected_goal_revision), cmd.expected_goal_revision)?;
    }
    let scheduled = match &cmd.decision {
        GoalIterationDecision::Complete { .. } => {
            goals::check_enabled(c, ctx).await?;
            // A provider result is never task completion. This branch is
            // allowed only after the canonical task.complete command.
            if task.lifecycle != TaskLifecycle::Completed {
                return Err(UNAVAILABLE);
            }
            check_revision(Some(cmd.expected_task_revision), task.revision)?;
            let revision = goal_revision(c, &ctx.owner, &task, cmd.goal_id, false).await?;
            check_revision(Some(cmd.expected_goal_revision), revision)?;
            let policy = settings(c, cmd.goal_id).await?.ok_or(UNAVAILABLE)?;
            check_revision(Some(row.settings_revision), policy.revision)?;
            None
        }
        action => {
            let policy = ready(c, ctx, &task, cmd.goal_id, cmd.expected_goal_revision, cmd.expected_task_revision).await?;
            check_revision(Some(row.settings_revision), policy.revision)?;
            match action {
                GoalIterationDecision::Hold { request_id, .. } => {
                    if let Some(id) = request_id {
                        let request = load_request(c, &ctx.owner, id.0).await?;
                        if request.task_id != Some(task.id) || !request.blocking || !request.state.is_unresolved() {
                            return Err(UNAVAILABLE);
                        }
                    }
                    None
                }
                GoalIterationDecision::Continue { choice } => {
                    if policy.dispatches >= policy.max_dispatches {
                        return Err(EXHAUSTED);
                    }
                    check_slot(c, task.id, row.recovery_id.as_deref()).await?;
                    let selected = cmd.choices.iter().find(|item| item.key == *choice).ok_or(ResourceError::Invalid)?;
                    Some(schedule(c, ctx, task.id, ctx.now + 1_000, "UTC", &selected.action).await?)
                }
                GoalIterationDecision::Wait { until_ms, timezone, reason } => {
                    if policy.dispatches >= policy.max_dispatches {
                        return Err(EXHAUSTED);
                    }
                    check_slot(c, task.id, row.recovery_id.as_deref()).await?;
                    Some(schedule(c, ctx, task.id, *until_ms, timezone, reason).await?)
                }
                GoalIterationDecision::Complete { .. } => unreachable!(),
            }
        }
    };
    if scheduled.is_none() {
        stop_recovery(c, ctx, &task, row.recovery_id.as_deref()).await?;
    }
    sqlx::query("UPDATE ledger_goal_iterations SET decision=?,continuation_id=? WHERE id=?")
        .bind(decision).bind(scheduled.as_ref().map(|r| r.id.to_string()))
        .bind(row.id).execute(&mut *c).await.map_err(unavailable)?;
    receipt.applied = true;
    receipt.goal = Some(GoalRef { id: cmd.goal_id, revision: cmd.expected_goal_revision });
    receipt.system_continuation = scheduled;
    Ok(receipt)
}

/// Check a goal-owned wait before the ordinary timer supervisor admits it.
pub(super) async fn admissible(c: &mut Conn, owner: &str, due: &system_admit::Due, task: &LedgerTask) -> Result<bool> {
    let member: Option<(String, String, i64, bool)> = sqlx::query_as(
        "SELECT i.goal_id,i.result,i.settings_revision, coalesce(i.recovery_id=?,0) AND i.decision IS NOT NULL
         FROM ledger_goal_iterations i WHERE i.recovery_id=? OR i.continuation_id=?",
    ).bind(&due.id).bind(&due.id).bind(&due.id).fetch_optional(&mut *c).await.map_err(unavailable)?;
    let Some((goal, payload, settings_revision, superseded)) = member else {
        return Ok(true);
    };
    if superseded || task.lifecycle != TaskLifecycle::Active
        || !goals::enabled(c, owner, &due.conversation.to_string()).await?
    {
        return Ok(false);
    }
    let goal = LedgerGoalId(Uuid::parse_str(&goal).map_err(unavailable)?);
    let Some(policy) = settings(c, goal).await? else {
        return Ok(false);
    };
    if policy.revision != settings_revision || policy.task_id != task.id.to_string()
        || policy.dispatches >= policy.max_dispatches
    {
        return Ok(false);
    }
    let waiting_on_owner: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=? AND task_id=?
         AND blocking=1 AND state IN ('open','response_received'))",
    )
    .bind(owner)
    .bind(task.id.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if waiting_on_owner {
        return Ok(false);
    }
    let result: GoalIterationResult = serde_json::from_str(&payload).map_err(unavailable)?;
    match goal_revision(c, owner, task, goal, true).await {
        Ok(revision) => Ok(revision == result.expected_goal_revision
            && task.revision == result.expected_task_revision),
        Err(ResourceError::NotFound) | Err(ResourceError::Conflict(_)) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Charge only an actual admission. Called in the same transaction as the
/// supervisor's input and continuation insert.
pub(super) async fn charge(c: &mut Conn, due: &system_admit::Due) -> Result<()> {
    sqlx::query(
        "UPDATE ledger_goal_iteration_settings SET dispatches=dispatches+1 WHERE goal_id IN
         (SELECT goal_id FROM ledger_goal_iterations WHERE recovery_id=? OR continuation_id=?)",
    ).bind(&due.id).bind(&due.id).execute(c).await.map_err(unavailable)?;
    Ok(())
}

pub(super) async fn project(c: &mut Conn, goal: LedgerGoalId) -> Result<Option<GoalIterationState>> {
    let Some(policy) = settings(c, goal).await? else { return Ok(None); };
    let latest: Option<IterationRow> = sqlx::query_as(
        "SELECT * FROM ledger_goal_iterations WHERE goal_id=? ORDER BY recorded_ms DESC,rowid DESC LIMIT 1",
    ).bind(goal.to_string()).fetch_optional(&mut *c).await.map_err(unavailable)?;
    let latest = match latest {
        Some(row) => {
            let continuation = match row.continuation_id.as_ref().or(row.recovery_id.as_ref()) {
                Some(id) => {
                    let stored = sqlx::query("SELECT * FROM ledger_system_continuations WHERE id=?")
                        .bind(id).fetch_optional(&mut *c).await.map_err(unavailable)?;
                    stored.as_ref().map(rows::system_continuation).transpose()?.as_ref().map(rows::ref_of_system)
                }
                None => None,
            };
            let decision = row.decision.as_deref().map(serde_json::from_str).transpose().map_err(unavailable)?.flatten();
            Some(GoalIteration {
                id: Uuid::parse_str(&row.id).map_err(unavailable)?,
                result: row.result()?,
                recorded_ms: row.recorded_ms,
                decision,
                continuation,
            })
        }
        None => None,
    };
    Ok(Some(GoalIterationState {
        task_id: LedgerTaskId(Uuid::parse_str(&policy.task_id).map_err(unavailable)?),
        max_dispatches: policy.max_dispatches,
        dispatches: policy.dispatches,
        latest,
    }))
}
