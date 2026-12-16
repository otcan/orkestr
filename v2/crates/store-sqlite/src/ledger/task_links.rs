//! Task-scoped relationships and read helpers over their canonical tables.
use super::command::{check_revision, Ctx};
use super::rows::{load_task, ref_of_task};
use super::*;

mod backfill;

pub(super) const LINKED_TASKS: &str = "ledger_task_goal_links l
    JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=l.owner_id";
pub(super) const LINKED_TASK_GOAL: &str =
    "g.id=l.goal_id AND g.owner_id=l.owner_id AND g.conversation_id=t.conversation_id";

pub(super) async fn load_for_change(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    id: LedgerTaskId,
    revision: i64,
) -> Result<LedgerTask> {
    let task = load_task(c, &ctx.owner, id.0).await?;
    ctx.enter(c, &task.conversation_id.to_string()).await?;
    check_revision(Some(revision), task.revision)?;
    Ok(task)
}

pub async fn goal_for_task(c: &mut Conn, owner: &str, task: &str) -> Result<Option<LedgerGoalId>> {
    let goal: Option<String> = sqlx::query_scalar(
        "SELECT goal_id FROM ledger_task_goal_links WHERE owner_id=? AND task_id=?",
    )
    .bind(owner)
    .bind(task)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    goal.map(|id| Uuid::parse_str(&id).map(LedgerGoalId))
        .transpose()
        .map_err(unavailable)
}

/// Canonical task IDs for the goal read projection, in owner-wide T-number order.
pub async fn task_ids_for_goal(
    c: &mut Conn,
    owner: &str,
    goal: LedgerGoalId,
) -> Result<Vec<LedgerTaskId>> {
    let ids: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM {LINKED_TASKS} JOIN ledger_goals g ON {LINKED_TASK_GOAL}
         WHERE l.owner_id=? AND l.goal_id=? ORDER BY t.number"
    ))
    .bind(owner)
    .bind(goal.to_string())
    .fetch_all(c)
    .await
    .map_err(unavailable)?;
    ids.iter()
        .map(|id| Uuid::parse_str(id).map(LedgerTaskId).map_err(unavailable))
        .collect()
}

/// Use the same displayed priority as the goal list, including legacy rows.
pub(super) fn numbered_goals() -> String {
    format!(
        "SELECT g.id, row_number() OVER (ORDER BY {}) AS number
         FROM ledger_goals g WHERE g.owner_id=?1 AND g.conversation_id=?2",
        super::goals::GOAL_ORDER,
    )
}

pub(super) async fn goal_number(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    goal: LedgerGoalId,
) -> Result<i64> {
    sqlx::query_scalar(&format!(
        "SELECT number FROM ({}) WHERE id=?3",
        numbered_goals(),
    ))
    .bind(owner)
    .bind(conversation)
    .bind(goal.to_string())
    .fetch_optional(c)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::NotFound)
}

pub(super) async fn assign_goal(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    goal: Option<LedgerGoalId>,
) -> Result<bool> {
    let id = task.id.to_string();
    let agent = matches!(ctx.caller, Caller::Agent { .. });
    if let Some(goal) = goal {
        let owner_authored: bool = sqlx::query_scalar(
            "SELECT coalesce(json_extract(state,'$.owner_authored'),0) FROM ledger_goals
             WHERE id=? AND owner_id=? AND conversation_id=?",
        )
        .bind(goal.to_string())
        .bind(&ctx.owner)
        .bind(task.conversation_id.to_string())
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?
        .ok_or(ResourceError::NotFound)?;
        if agent && owner_authored {
            return Err(ResourceError::Conflict("ledger_goal_owner_authored"));
        }
    }
    if agent {
        check_agent_assignment(c, &ctx.owner, &id).await?;
    }
    let changed = match goal {
        Some(goal) => {
            sqlx::query(
                "INSERT INTO ledger_task_goal_links(owner_id,task_id,goal_id,set_by,set_ms)
                 VALUES(?,?,?,?,?) ON CONFLICT(task_id) DO UPDATE SET
                 goal_id=excluded.goal_id,set_by=excluded.set_by,set_ms=excluded.set_ms
                 WHERE ledger_task_goal_links.goal_id<>excluded.goal_id",
            )
            .bind(&ctx.owner)
            .bind(id)
            .bind(goal.to_string())
            .bind(ctx.caller.actor().as_str())
            .bind(ctx.now)
            .execute(c)
            .await
        }
        None => {
            sqlx::query("DELETE FROM ledger_task_goal_links WHERE owner_id=? AND task_id=?")
                .bind(&ctx.owner)
                .bind(id)
                .execute(c)
                .await
        }
    };
    Ok(changed.map_err(unavailable)?.rows_affected() != 0)
}

/// Attach new membership from the validated work-contract receipt. This
/// cannot overwrite an existing assignment or change the owner's goal.
pub(super) async fn attach_mandated_goal(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: LedgerTaskId,
) -> Result<()> {
    let result = sqlx::query(
        "INSERT INTO ledger_task_goal_links(owner_id,task_id,goal_id,set_by,set_ms)
         SELECT owner_id,task_id,goal_id,'agent',? FROM ledger_work_authority_sources
         WHERE owner_id=? AND task_id=?",
    )
    .bind(ctx.now)
    .bind(&ctx.owner)
    .bind(task.to_string())
    .execute(c)
    .await
    .map_err(unavailable)?;
    if result.rows_affected() != 1 {
        return Err(ResourceError::Unavailable);
    }
    Ok(())
}

async fn check_agent_assignment(c: &mut Conn, owner: &str, task: &str) -> Result<()> {
    let existing: Option<(bool, bool)> = sqlx::query_as(&format!(
        "SELECT l.set_by='owner',coalesce(json_extract(g.state,'$.owner_authored'),0)
         FROM {LINKED_TASKS} LEFT JOIN ledger_goals g ON {LINKED_TASK_GOAL}
         WHERE l.owner_id=? AND l.task_id=?"
    ))
    .bind(owner)
    .bind(task)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    match existing {
        Some((true, _)) => Err(ResourceError::Unauthorized),
        Some((false, true)) => Err(ResourceError::Conflict("ledger_goal_owner_authored")),
        _ => Ok(()),
    }
}

pub(super) async fn change_message(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    message: Uuid,
    origin: Option<TaskLinkOrigin>,
) -> Result<bool> {
    let message = message.to_string();
    let here: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE owner_id=? AND conversation_id=? AND id=?)",
    )
    .bind(&ctx.owner)
    .bind(task.conversation_id.to_string())
    .bind(&message)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if !here {
        return Err(ResourceError::NotFound);
    }
    if origin.is_none() && matches!(ctx.caller, Caller::Agent { .. }) {
        let protected: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ledger_task_message_links
             WHERE owner_id=? AND message_id=? AND task_id=? AND origin<>'agent')",
        )
        .bind(&ctx.owner)
        .bind(&message)
        .bind(task.id.to_string())
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
        if protected {
            return Err(ResourceError::Unauthorized);
        }
    }
    let changed = match origin {
        Some(origin) => sqlx::query(
            "INSERT INTO ledger_task_message_links(owner_id,message_id,task_id,origin,created_ms)
             VALUES(?,?,?,?,?) ON CONFLICT(owner_id,message_id,task_id) DO NOTHING",
        )
        .bind(&ctx.owner)
        .bind(&message)
        .bind(task.id.to_string())
        .bind(origin.as_str())
        .bind(ctx.now)
        .execute(c)
        .await,
        None => sqlx::query(
            "DELETE FROM ledger_task_message_links WHERE owner_id=? AND message_id=? AND task_id=?",
        )
        .bind(&ctx.owner)
        .bind(&message)
        .bind(task.id.to_string())
        .execute(c)
        .await,
    };
    Ok(changed.map_err(unavailable)?.rows_affected() != 0)
}

pub(super) async fn record_change(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    event: &str,
) -> Result<LedgerTask> {
    sqlx::query("UPDATE ledger_tasks SET revision=revision+1,updated_ms=? WHERE id=?")
        .bind(ctx.now)
        .bind(task.id.to_string())
        .execute(&mut *c)
        .await
        .map_err(unavailable)?;
    log_change(c, ctx, task, task.revision + 1, event).await?;
    load_task(c, &ctx.owner, task.id.0).await
}

pub(super) async fn log_change(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    revision: i64,
    event: &str,
) -> Result<()> {
    ctx.log()
        .append(
            c,
            &task.conversation_id.to_string(),
            "task",
            &task.id.to_string(),
            revision,
            event,
        )
        .await
}

pub(super) async fn set_goal(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &TaskSetGoal,
) -> Result<LedgerReceipt> {
    let mut task = load_for_change(c, ctx, cmd.task_id, cmd.expected_revision).await?;
    let mut receipt = ctx.receipt("task.set_goal");
    receipt.applied = assign_goal(c, ctx, &task, cmd.goal_id).await?;
    if receipt.applied {
        task = record_change(c, ctx, &task, "task.goal_set").await?;
    }
    receipt.task = Some(ref_of_task(&task));
    Ok(receipt)
}

pub(super) async fn link_message(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &TaskMessageLink,
    link: bool,
) -> Result<LedgerReceipt> {
    let mut task = load_for_change(c, ctx, cmd.task_id, cmd.expected_revision).await?;
    let origin = link.then_some(if ctx.caller.is_owner() {
        TaskLinkOrigin::Owner
    } else {
        TaskLinkOrigin::Agent
    });
    let mut receipt = ctx.receipt(if link {
        "task.link_message"
    } else {
        "task.unlink_message"
    });
    receipt.applied = change_message(c, ctx, &task, cmd.message_id, origin).await?;
    if receipt.applied {
        let event = if link {
            "task.message_linked"
        } else {
            "task.message_unlinked"
        };
        task = record_change(c, ctx, &task, event).await?;
    }
    receipt.task = Some(ref_of_task(&task));
    Ok(receipt)
}
