//! Task creation and editing through authenticated owner surfaces.
use super::command::{task_complete, Ctx};
use super::control::task_control;
use super::rows::{load_task, ref_of_task};
use super::task_links::{assign_goal, change_message, load_for_change, log_change, record_change};
use super::*;

pub(super) async fn insert_task(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    command: &TaskCreate,
) -> Result<LedgerTask> {
    let id = Uuid::new_v4();
    let number = next_number(c, false, &ctx.owner).await?;
    let lifecycle = command.lifecycle.unwrap_or(TaskLifecycle::Active);
    sqlx::query("INSERT INTO ledger_tasks(id,owner_id,conversation_id,number,task_key,title,outcome,acceptance,lifecycle,control,priority,deadline_ms,deadline_timezone,parent_task_id,revision,created_by,created_ms,updated_ms) VALUES(?,?,?,?,?,?,?,?,?,'enabled',?,?,?,?,1,?,?,?)")
        .bind(id.to_string()).bind(&ctx.owner).bind(conversation).bind(number).bind(&command.task_key)
        .bind(&command.title).bind(&command.outcome).bind(&command.acceptance).bind(lifecycle.as_str())
        .bind(i64::from(command.priority.unwrap_or(1))).bind(command.deadline_ms).bind(&command.deadline_timezone)
        .bind(command.parent_task_id.map(|p| p.to_string())).bind(ctx.caller.actor().as_str()).bind(ctx.now).bind(ctx.now)
        .execute(&mut *c).await.map_err(unavailable)?;
    ctx.log()
        .append(c, conversation, "task", &id.to_string(), 1, "task.created")
        .await?;
    ctx.link(c, LedgerTaskId(id)).await?;
    load_task(c, &ctx.owner, id).await
}

pub(super) async fn create(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &TaskOwnerCreate,
) -> Result<LedgerReceipt> {
    let source = match ctx.caller {
        Caller::Owner { source_message, .. } => *source_message,
        _ => return Err(ResourceError::Unauthorized),
    };
    if !(cmd.origin == TaskLinkOrigin::Owner && source.is_none()
        || cmd.origin == TaskLinkOrigin::Intake
            && source.is_some_and(|id| cmd.source_message_ids == [id]))
    {
        return Err(ResourceError::Unauthorized);
    }
    let conversation = cmd.conversation_id.to_string();
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversations WHERE id=? AND owner_id=?)")
            .bind(&conversation)
            .bind(&ctx.owner)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
    if !exists {
        return Err(ResourceError::NotFound);
    }
    ctx.enter(c, &conversation).await?;
    let task = insert_task(
        c,
        ctx,
        &conversation,
        &TaskCreate {
            task_key: source.map_or_else(
                || format!("owner:{}", crate::digest(ctx.command_id)),
                |id| format!("intake:{id}"),
            ),
            title: cmd.title.clone(),
            outcome: cmd.title.clone(),
            acceptance: cmd.done_when.clone(),
            priority: None,
            deadline_ms: cmd.due_ms,
            deadline_timezone: None,
            parent_task_id: None,
            lifecycle: Some(if cmd.start_now {
                TaskLifecycle::Active
            } else {
                TaskLifecycle::Planned
            }),
            registration: None,
        },
    )
    .await?;
    assign_goal(c, ctx, &task, cmd.goal_id).await?;
    for message in &cmd.source_message_ids {
        change_message(c, ctx, &task, *message, Some(cmd.origin)).await?;
    }
    let mut receipt = ctx.receipt("task.owner_create");
    receipt.applied = true;
    receipt.task = Some(ref_of_task(&task));
    Ok(receipt)
}

/// Use the ordinary controls so a status edit holds, releases or retires the
/// same inputs and waits as the corresponding Ledger action.
pub(super) async fn control(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &mut LedgerTask,
    operation: TaskControlOp,
) -> Result<LedgerReceipt> {
    let receipt = task_control(
        c,
        ctx,
        &TaskControlCommand {
            task_id: task.id,
            expected_revision: Some(task.revision),
            operation,
            until_ms: None,
            reason: None,
            source_message_id: None,
        },
    )
    .await?;
    if receipt.applied {
        *task = load_task(c, &ctx.owner, task.id.0).await?;
    }
    Ok(receipt)
}

#[derive(Default, PartialEq, Eq)]
pub(super) enum EditEffect {
    #[default]
    None,
    Resumed,
    Retired,
}

#[derive(Default)]
struct StatusChange {
    fields_changed: bool,
    note: Option<String>,
    effect: EditEffect,
}

impl StatusChange {
    fn retiring(receipt: LedgerReceipt) -> Self {
        Self {
            effect: if receipt.applied {
                EditEffect::Retired
            } else {
                EditEffect::None
            },
            note: receipt.note,
            ..Self::default()
        }
    }
}

async fn transition(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &mut LedgerTask,
    status: OwnerTaskStatus,
) -> Result<StatusChange> {
    use OwnerTaskStatus::*;
    if super::task_center::owner_status(c, &ctx.owner, task.id, ctx.now).await? == status {
        return Ok(StatusChange::default());
    }
    if task.lifecycle.is_closed() {
        control(c, ctx, task, TaskControlOp::Reopen).await?;
    }
    match status {
        Done => {
            let reference = match ctx.caller {
                Caller::Owner {
                    source_message: Some(message),
                    ..
                } => format!("owner-confirmed:{message}"),
                _ => "owner-confirmed".into(),
            };
            let receipt = task_complete(
                c,
                ctx,
                &TaskComplete {
                    task_id: task.id,
                    expected_revision: Some(task.revision),
                    summary: "Owner confirmed completion.".into(),
                    evidence: vec![Evidence {
                        kind: EvidenceKind::Decision,
                        reference,
                        sha256: None,
                        validation: "Confirmed by the authenticated owner.".into(),
                    }],
                },
            )
            .await?;
            *task = load_task(c, &ctx.owner, task.id.0).await?;
            Ok(StatusChange::retiring(receipt))
        }
        Dropped => {
            let receipt = control(c, ctx, task, TaskControlOp::Cancel).await?;
            Ok(StatusChange::retiring(receipt))
        }
        Waiting => {
            let receipt = control(c, ctx, task, TaskControlOp::Pause).await?;
            let applied = receipt.applied;
            let mut change = StatusChange::retiring(receipt);
            let clear_timed_pause = task.paused_until_ms.is_some();
            if clear_timed_pause {
                sqlx::query("UPDATE ledger_tasks SET paused_until_ms=NULL WHERE id=?")
                    .bind(task.id.to_string())
                    .execute(c)
                    .await
                    .map_err(unavailable)?;
            }
            change.fields_changed = clear_timed_pause;
            change.note = change.note.filter(|_| applied);
            Ok(change)
        }
        Planned | Active => {
            let resumed = task.control == TaskControl::Paused
                && control(c, ctx, task, TaskControlOp::Resume).await?.applied;
            let lifecycle = if status == Planned {
                TaskLifecycle::Planned
            } else {
                TaskLifecycle::Active
            };
            let changed = lifecycle != task.lifecycle;
            if changed {
                sqlx::query("UPDATE ledger_tasks SET lifecycle=? WHERE id=?")
                    .bind(lifecycle.as_str())
                    .bind(task.id.to_string())
                    .execute(c)
                    .await
                    .map_err(unavailable)?;
            }
            Ok(StatusChange {
                fields_changed: changed,
                effect: if resumed {
                    EditEffect::Resumed
                } else {
                    EditEffect::None
                },
                ..StatusChange::default()
            })
        }
    }
}

pub(super) async fn edit(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &TaskOwnerEdit,
) -> Result<(LedgerReceipt, EditEffect)> {
    if !ctx.caller.is_owner() {
        return Err(ResourceError::Unauthorized);
    }
    let mut task = load_for_change(c, ctx, cmd.task_id, cmd.expected_revision).await?;
    let mut receipt = ctx.receipt("task.owner_edit");
    let status = match cmd.status {
        Some(status) => transition(c, ctx, &mut task, status).await?,
        None => StatusChange::default(),
    };
    let title = cmd.title.as_deref().unwrap_or(&task.title);
    let acceptance = cmd.done_when.as_deref().unwrap_or(&task.acceptance);
    let deadline = cmd.due_ms.unwrap_or(task.deadline_ms);
    let fields_changed =
        title != task.title || acceptance != task.acceptance || deadline != task.deadline_ms;
    if fields_changed {
        sqlx::query(
            "UPDATE ledger_tasks SET title=?,acceptance=?,deadline_ms=?,
                 deadline_timezone=CASE WHEN deadline_ms IS ? THEN deadline_timezone END WHERE id=?",
        )
        .bind(title).bind(acceptance).bind(deadline).bind(deadline).bind(task.id.to_string())
        .execute(&mut *c).await.map_err(unavailable)?;
    }
    let goal_changed = match cmd.goal_id {
        Some(goal) => assign_goal(c, ctx, &task, goal).await?,
        None => false,
    };
    if status.fields_changed || fields_changed || goal_changed {
        task = record_change(c, ctx, &task, "task.owner_edited").await?;
    } else if task.revision != cmd.expected_revision {
        log_change(c, ctx, &task, task.revision, "task.owner_edited").await?;
    }
    receipt.applied = task.revision != cmd.expected_revision;
    receipt.task = Some(ref_of_task(&task));
    receipt.note = status.note;
    Ok((receipt, status.effect))
}
