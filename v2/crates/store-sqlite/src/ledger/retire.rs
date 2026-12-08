//! Owner pause, cancel or completion of a task whose continuation input is
//! already queued (ORK-886). In the command's transaction the owner retires
//! the unstarted input through the existing retirement path, after
//! withdrawing its still-queued Core-owned `source-continuation:` window
//! intent (the existing retirement refuses an input with a pending intent).
//! Both are operations the owner's session already has. Started (claimed,
//! admitted, running) work is never touched: the continuation stays queued,
//! the observer follows its run, and the running turn sees the task's new
//! state through the ledger. An agent caller never retires an input.
use super::command::Ctx;
use super::*;
use crate::production_runtime::retired_inputs::{retire_if_unstarted, InputRetirement};
use orkestr_v2_contracts::MessageId;

/// Retirement reasons (shown with the retired input).
pub(super) const PAUSED: &str = "The owner paused this task in the task ledger before it started";
pub(super) const CANCELLED: &str =
    "The owner cancelled this task in the task ledger before it started";
pub(super) const COMPLETED: &str =
    "This task was completed in the task ledger before this input started";
pub(super) const REPLACED: &str =
    "The owner retried this answer in the task ledger before it started";

/// What becomes of a queued continuation whose input is retired.
#[derive(Clone, Copy)]
pub(super) enum Settle {
    /// `held(paused)`; an owner resume admits a fresh input.
    Pause,
    /// `cancelled`, retired with this reason.
    Close(&'static str),
}

/// Settle the task's queued continuations. Returns the receipt note when an
/// input stays: `already_started` (the owner's retirement found it claimed
/// or running) or `already_queued` (an agent caller, which never retires).
pub(super) async fn settle_queued(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    settle: Settle,
) -> Result<Option<&'static str>> {
    // Only the ledger's own inputs (`ledger:` keys, and `ledger-system:`
    // ones of system continuations) are ever retired here; any other
    // carrier is the owner's own message and counts as started.
    let rows: Vec<(String, Option<String>, bool)> = sqlx::query_as("SELECT k.id,k.message_id,coalesce(substr(m.request_key,1,7)='ledger:' OR substr(m.request_key,1,14)='ledger-system:',0) FROM ledger_continuations k LEFT JOIN messages m ON m.id=k.message_id AND m.owner_id=k.owner_id WHERE k.task_id=? AND k.owner_id=? AND k.state='queued' ORDER BY k.created_ms,k.id")
        .bind(task.id.to_string()).bind(&ctx.owner)
        .fetch_all(&mut *c).await.map_err(unavailable)?;
    let (state, hold, event, reason) = match settle {
        Settle::Pause => (
            ContinuationState::Held,
            Some(ContinuationHold::Paused),
            "continuation.held",
            PAUSED,
        ),
        Settle::Close(reason) => (
            ContinuationState::Cancelled,
            None,
            "continuation.cancelled",
            reason,
        ),
    };
    let conversation = ConversationId(task.conversation_id);
    let mut note = None;
    for (id, message, ledger_input) in rows {
        if !ctx.caller.is_owner() {
            note = Some("already_queued");
            continue;
        }
        if let Some(message) = message {
            let message = MessageId(Uuid::parse_str(&message).map_err(unavailable)?);
            let owner = ctx.caller.owner();
            if !ledger_input || !retire_input(c, owner, &conversation, &message, reason).await? {
                note = Some("already_started");
                continue;
            }
        }
        // The retired input is no longer this continuation's carrier.
        sqlx::query("UPDATE ledger_continuations SET state=?,hold=?,message_id=NULL,run_id=NULL,updated_ms=? WHERE id=? AND state='queued'")
            .bind(state.as_str()).bind(hold.map(|h| h.as_str())).bind(ctx.now).bind(&id)
            .execute(&mut *c).await.map_err(unavailable)?;
        ctx.log()
            .append(c, &conversation.to_string(), "continuation", &id, 0, event)
            .await?;
    }
    Ok(note)
}

/// Withdraw the input's queued Core-owned intent (`source-continuation:`,
/// or `ledger-window:` of a system continuation) and retire the input,
/// both or neither (a savepoint). `false`: it already started.
pub(super) async fn retire_input(
    c: &mut Conn,
    owner: &OwnerId,
    conversation: &ConversationId,
    message: &MessageId,
    reason: &str,
) -> Result<bool> {
    let mut point = sqlx::Connection::begin(&mut *c)
        .await
        .map_err(unavailable)?;
    sqlx::query("UPDATE execution_window_queue SET state='withdrawn',withdrawal='input_unavailable' WHERE owner_id=? AND conversation_id=? AND message_id=? AND state='queued' AND (substr(request_key,1,20)='source-continuation:' OR substr(request_key,1,14)='ledger-window:')")
        .bind(owner.to_string()).bind(conversation.to_string()).bind(message.to_string())
        .execute(&mut *point).await.map_err(unavailable)?;
    // One retirement per input: the key names the message, because one
    // continuation can be paused, resumed with a fresh input and paused again.
    let key = format!("ledger-retire:{message}");
    match retire_if_unstarted(&mut point, owner, conversation, message, &key, reason).await {
        Ok(InputRetirement::Retired | InputRetirement::AlreadyRetired) => {
            point.commit().await.map_err(unavailable)?;
            Ok(true)
        }
        Ok(InputRetirement::NotRetirable) => {
            point.rollback().await.map_err(unavailable)?;
            Ok(false)
        }
        Err(_) => Err(ResourceError::Unavailable),
    }
}
