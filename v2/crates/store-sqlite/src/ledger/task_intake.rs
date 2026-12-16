//! Register tasks from trusted owner chat and undo automatic registrations.
use super::command::{task_create, Ctx};
use super::rows::{load_task, ref_of_task};
use super::source::{served_owner_message, task_channel, task_input};
use super::task_links::{assign_goal, change_message, goal_for_task, goal_number, record_change};
use super::task_owner::control;
use super::*;
use orkestr_v2_application::StoreError;

const AUTO_REGISTERED: &str = "task.auto_registered";
const UNDONE: &str = "task.not_a_task";
const NOT_UNDO: ResourceError = ResourceError::Conflict("ledger_source_not_task_undo");

fn bounded(value: &str, max: usize) -> &str {
    value[..value.floor_char_boundary(max)].trim_end()
}

fn task_words(text: &str) -> Option<&str> {
    let words = text.trim();
    let (prefix, rest) = words.split_at_checked(5)?;
    if prefix.eq_ignore_ascii_case("task:") {
        return Some(rest);
    }
    (prefix.eq_ignore_ascii_case("/task") && rest.chars().next().is_none_or(char::is_whitespace))
        .then_some(rest)
}

fn is_undo(words: &str) -> bool {
    words.trim().eq_ignore_ascii_case("Not a task")
}

async fn in_enrollment(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    accepted: i64,
) -> Result<bool> {
    let participating = enrollment::PARTICIPATING;
    sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM ledger_enrollments n WHERE
        n.owner_id=? AND n.conversation_id=? AND n.enrolled_ms<=? AND {participating})"
    ))
    .bind(owner)
    .bind(conversation)
    .bind(accepted)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

/// Run in the original attributed intake transaction, after author and reply
/// provenance are durable in that transaction and before any provider sees it.
pub(crate) async fn on_admission(
    tx: &mut Conn,
    owner: &OwnerId,
    conversation: &ConversationId,
    message: Uuid,
    text: &str,
) -> std::result::Result<(), StoreError> {
    let words = binding_text::body(text);
    if task_words(words).is_none() && !is_undo(words) {
        return Ok(());
    }
    let mut savepoint = sqlx::Connection::begin(tx)
        .await
        .map_err(|_| StoreError::Unavailable)?;
    match consider(&mut savepoint, owner, conversation, message).await {
        Ok(()) => savepoint
            .commit()
            .await
            .map_err(|_| StoreError::Unavailable),
        Err(ResourceError::Unavailable) => Err(StoreError::Unavailable),
        Err(_) => savepoint
            .rollback()
            .await
            .map_err(|_| StoreError::Unavailable),
    }
}

async fn consider(
    tx: &mut Conn,
    owner: &OwnerId,
    conversation: &ConversationId,
    message: Uuid,
) -> Result<()> {
    let me = owner.to_string();
    let here = conversation.to_string();
    let found = owner_message(tx, &me, &here, message).await?;
    let Some(input) = task_input(tx, message, &found).await? else {
        return Ok(());
    };
    let requested = task_words(&input.text);
    let undo = is_undo(&input.text);
    if requested.is_none() && !undo {
        return Ok(());
    }
    let Some(accepted) = input.accepted_ms else {
        return Ok(());
    };
    if !in_enrollment(tx, &me, &here, accepted).await? {
        return Ok(());
    }
    let caller = Caller::Owner {
        owner: owner.clone(),
        channel: task_channel(&found),
        source_message: Some(message),
        binding: None,
    };
    let (command_id, command) = if let Some(words) = requested {
        let first = words.lines().next().unwrap_or("").trim();
        let title = if first.is_empty() {
            "Untitled task"
        } else {
            bounded(first, LEDGER_TITLE_MAX)
        };
        let details = words.trim();
        let done_when = if details.is_empty() {
            "Confirm the desired result with the owner."
        } else {
            bounded(details, LEDGER_TEXT_MAX)
        };
        if !valid_ledger_text(title, LEDGER_TITLE_MAX)
            || !valid_ledger_text(done_when, LEDGER_TEXT_MAX)
        {
            return Ok(());
        }
        (
            format!("task-intake:{message}"),
            LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                conversation_id: conversation.clone(),
                title: title.into(),
                done_when: done_when.into(),
                due_ms: None,
                goal_id: None,
                source_message_ids: vec![message],
                origin: TaskLinkOrigin::Intake,
                start_now: false,
            }),
        )
    } else {
        let Some(task) = undo_target(tx, &me, &here, message, &input).await? else {
            return Ok(());
        };
        if !has_event(tx, &me, task.id, AUTO_REGISTERED).await? {
            return Ok(());
        }
        (
            format!("task-undo:{message}"),
            LedgerCommand::TaskNotATask(TaskNotATask {
                task_id: task.id,
                expected_revision: task.revision,
                source_message_id: None,
            }),
        )
    };
    let envelope = LedgerCommandEnvelope {
        command_id,
        command,
    };
    if let command::Applied::Fresh(fresh) = command::apply_unstored(tx, &caller, &envelope).await? {
        fresh.store(tx).await?;
    }
    // A task command can quote a reply that also mentioned R-n. Mark the
    // input considered so it cannot answer a request as a side effect.
    sqlx::query("INSERT INTO ledger_message_links(owner_id,message_id,conversation_id,binding,considered_ms)
                 VALUES(?,?,?,'none',?) ON CONFLICT(owner_id,message_id) DO NOTHING")
        .bind(&me).bind(message.to_string()).bind(&here).bind(now_ms())
        .execute(tx).await.map_err(unavailable)?;
    Ok(())
}

pub(super) async fn auto_create(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &TaskCreate,
) -> Result<LedgerReceipt> {
    let Caller::Agent {
        conversation,
        input,
        ..
    } = ctx.caller
    else {
        return Err(ResourceError::Unauthorized);
    };
    let registration = cmd.registration.as_ref().ok_or(ResourceError::Invalid)?;
    let source = registration.source_message_id.unwrap_or(*input);
    let conversation = conversation.to_string();
    ctx.enter(c, &conversation).await?;
    let found = served_owner_message(c, ctx.caller, &conversation, source).await?;
    let Some(input) = task_input(c, source, &found).await? else {
        return Err(ResourceError::Conflict("ledger_source_not_owner"));
    };
    if task_words(&input.text).is_some() || is_undo(&input.text) {
        return Err(ResourceError::Conflict("ledger_task_explicit_intake"));
    }
    if cmd.title.contains(['\n', '\r']) {
        return Err(ResourceError::Invalid);
    }
    let key = format!("auto:{source}");
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_tasks WHERE owner_id=? AND conversation_id=? AND task_key=?",
    )
    .bind(&ctx.owner)
    .bind(&conversation)
    .bind(&key)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let existing = match existing {
        Some(id) => Some(id),
        None => {
            super::work_contract::equivalent_task(c, &ctx.owner, &conversation, source, cmd, true)
                .await?
        }
    };
    if let Some(id) = existing {
        let task = load_task(c, &ctx.owner, Uuid::parse_str(&id).map_err(unavailable)?).await?;
        let mut receipt = ctx.receipt("task.create");
        receipt.task = Some(ref_of_task(&task));
        receipt.note = Some("already_registered".into());
        return Ok(receipt);
    }
    let mut registration_command = cmd.clone();
    registration_command.task_key = key;
    let mut receipt = task_create(c, ctx, &registration_command).await?;
    let id = receipt.task.as_ref().ok_or(ResourceError::Unavailable)?.id;
    let task = load_task(c, &ctx.owner, id.0).await?;
    assign_goal(c, ctx, &task, registration.goal_id).await?;
    change_message(c, ctx, &task, source, Some(TaskLinkOrigin::Auto)).await?;
    let task = record_change(c, ctx, &task, AUTO_REGISTERED).await?;
    receipt.task = Some(ref_of_task(&task));
    let goal = match goal_for_task(c, &ctx.owner, &task.id.to_string()).await? {
        Some(goal) => format!(
            "Goal {}",
            goal_number(c, &ctx.owner, &conversation, goal).await?
        ),
        None => "No goal".into(),
    };
    receipt.registration_confirmation = Some(format!(
        "Task {} registered: {} -> {goal}. Reply 'Not a task' to undo.",
        task.short_ref, task.title,
    ));
    Ok(receipt)
}

async fn has_event(c: &mut Conn, owner: &str, task: LedgerTaskId, event: &str) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_events WHERE owner_id=? AND entity_id=? AND entity='task' AND event=?)")
        .bind(owner).bind(task.to_string()).bind(event).fetch_one(c).await.map_err(unavailable)
}

fn confirmation_number<'a>(parts: impl IntoIterator<Item = &'a str>) -> Option<i64> {
    let mut confirmation = None;
    for part in parts {
        let mut matching = part.match_indices("Task T-").filter_map(|(start, prefix)| {
            let rest = &part[start + prefix.len()..];
            let end = rest.find(|ch: char| !ch.is_ascii_digit())?;
            if !rest[end..].starts_with(" registered: ") {
                return None;
            }
            rest[..end].parse::<i64>().ok().filter(|n| *n > 0)
        });
        let Some(number) = matching.next() else {
            continue;
        };
        // A quote is a single part and must contain exactly one match.
        // Separate provider snapshots can repeat the same confirmation.
        if matching.next().is_some() || confirmation.is_some_and(|previous| previous != number) {
            return None;
        }
        confirmation = Some(number);
    }
    confirmation
}

async fn undo_target(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    source: Uuid,
    input: &OwnerInput,
) -> Result<Option<LedgerTask>> {
    // A structured quote takes precedence. Without one, use the most recent
    // accepted Deep reply that preceded this exact owner input.
    let number = if let Some(quote) = input.context.as_ref().and_then(|ctx| ctx.quote_ref()) {
        (quote.is_own_reply && !quote.unavailable)
            .then(|| confirmation_number([quote.text.as_str()]))
            .flatten()
    } else {
        let parts: Vec<String> = sqlx::query_scalar(include_str!("task_intake_reply.sql"))
            .bind(owner)
            .bind(conversation)
            .bind(source.to_string())
            .fetch_all(&mut *c)
            .await
            .map_err(unavailable)?;
        confirmation_number(parts.iter().map(String::as_str))
    };
    let Some(number) = number else {
        return Ok(None);
    };
    let id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_tasks WHERE owner_id=? AND conversation_id=? AND number=? AND created_ms<=?",
    ).bind(owner).bind(conversation).bind(number).bind(input.accepted_ms.unwrap_or_default())
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    match id {
        Some(id) => load_task(c, owner, Uuid::parse_str(&id).map_err(unavailable)?)
            .await
            .map(Some),
        None => Ok(None),
    }
}

pub(super) async fn undo(c: &mut Conn, ctx: &Ctx<'_>, cmd: &TaskNotATask) -> Result<LedgerReceipt> {
    let task = load_task(c, &ctx.owner, cmd.task_id.0).await?;
    let conversation = task.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    if ctx.caller.is_owner() {
        return undo_verified(c, ctx, task, cmd.expected_revision).await;
    }
    let Caller::Agent { input, .. } = ctx.caller else {
        return Err(ResourceError::Unauthorized);
    };
    let source = cmd.source_message_id.unwrap_or(*input);
    let found = served_owner_message(c, ctx.caller, &conversation, source).await?;
    let input = task_input(c, source, &found)
        .await?
        .filter(|input| is_undo(&input.text))
        .ok_or(NOT_UNDO)?;
    if undo_target(c, &ctx.owner, &conversation, source, &input)
        .await?
        .map(|t| t.id)
        != Some(task.id)
    {
        return Err(NOT_UNDO);
    }
    let caller = Caller::Owner {
        owner: ctx.caller.owner().clone(),
        channel: task_channel(&found),
        source_message: Some(source),
        binding: None,
    };
    let verified = Ctx {
        caller: &caller,
        owner: ctx.owner.clone(),
        ..*ctx
    };
    undo_verified(c, &verified, task, cmd.expected_revision).await
}

async fn undo_verified(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    mut task: LedgerTask,
    expected_revision: i64,
) -> Result<LedgerReceipt> {
    let mut receipt = ctx.receipt("task.not_a_task");
    if !has_event(c, &ctx.owner, task.id, AUTO_REGISTERED).await? {
        return Err(ResourceError::Conflict("ledger_task_not_auto_registered"));
    }
    if !has_event(c, &ctx.owner, task.id, UNDONE).await? {
        command::check_revision(Some(expected_revision), task.revision)?;
        if task.lifecycle == TaskLifecycle::Completed {
            control(c, ctx, &mut task, TaskControlOp::Reopen).await?;
        }
        if task.lifecycle != TaskLifecycle::Cancelled {
            receipt.note = control(c, ctx, &mut task, TaskControlOp::Cancel)
                .await?
                .note;
        }
        assign_goal(c, ctx, &task, None).await?;
        sqlx::query("DELETE FROM ledger_task_message_links WHERE owner_id=? AND task_id=?")
            .bind(&ctx.owner)
            .bind(task.id.to_string())
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        task = record_change(c, ctx, &task, UNDONE).await?;
        receipt.applied = true;
    }
    receipt.task = Some(ref_of_task(&task));
    Ok(receipt)
}
