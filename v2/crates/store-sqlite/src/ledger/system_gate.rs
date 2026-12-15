//! The admission gate of a due system continuation (ORK-896): every
//! condition, again, inside the supervisor's admission transaction. A
//! deferral keeps the row scheduled with a retry time; a closure cancels
//! it; otherwise the system input is admitted (`system_admit.rs`).
use super::rows::load_task;
use super::system_admit::{render, system_event, Due, SYSTEM_INPUT_KEY};
use super::system_limits::{
    chain, limits_in, needs_direction, next_step, open_direction, RAN_OR_MAY_RUN,
};
use super::*;
use crate::history_import::timers::input::stop_revoked;
use orkestr_v2_contracts::MessageInput;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
/// A release cut's holds are released minutes after the new process started.
const CUT_RETRY_MS: i64 = 30_000;

/// Facts the pass reads with runtime authority before the gate.
pub(crate) struct Facts {
    /// Restricted thread or archived chat (`thread_asks::unavailable_conversation`).
    pub unavailable: bool,
    /// The owner's execution-window queue has no room.
    pub queue_full: bool,
    /// A release cut this process accepted (ORK-902) still holds inputs of
    /// the conversation (`production_runtime/ledger_system.rs`).
    pub held_by_cut: bool,
    pub goal_completion_enabled: bool,
    pub now: i64,
}

/// The visible event of a deferral for a release cut's held inputs; the
/// deferral itself is `conversation_unavailable` (migration 0110 fixes the
/// set of reasons).
pub(super) const DEFERRED_BY_CUT: &str = "continuation.system_deferred_by_release_cut";
const DEFERRED: &str = "continuation.system_deferred";

pub(crate) enum Gate {
    /// Admit this input now.
    Admit(MessageInput),
    /// Not now: the row stays scheduled with its deferral and retry time.
    Deferred,
    /// Closed without admission (owner Stop, closed task, owner direction).
    Closed,
}

/// Every condition, again, at admission. A deferral or closure is written
/// here; an admission is written by `system_admit::admitted` after the input exists.
pub(crate) async fn gate(c: &mut Conn, owner: &OwnerId, due: &Due, facts: &Facts) -> Result<Gate> {
    let me = owner.to_string();
    let task = load_task(c, &me, due.task.0).await?;
    if task.lifecycle.is_closed() {
        close(c, &me, due, SystemClosed::TaskClosed, facts.now).await?;
        return Ok(Gate::Closed);
    }
    let conversation = due.conversation.to_string();
    let revoked: bool = sqlx::query_scalar(&format!("SELECT {}", stop_revoked("?1", "?2", "?3")))
        .bind(&me)
        .bind(&conversation)
        .bind(due.stop_cut)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    if revoked {
        close(c, &me, due, SystemClosed::OwnerStop, facts.now).await?;
        return Ok(Gate::Closed);
    }
    let (limits, _) = limits_in(c, &me, &conversation).await?;
    let now = facts.now;
    let iteration = super::continuous::admission(c, &me, &due.id, now).await?;
    if iteration == super::continuous::Admission::Stale {
        close(c, &me, due, SystemClosed::Replaced, now).await?;
        return Ok(Gate::Closed);
    }
    let goal_completion =
        super::goal_completion::admission(c, &me, due, facts.goal_completion_enabled).await?;
    if matches!(goal_completion, super::goal_completion::Admission::Stale) {
        close(c, &me, due, SystemClosed::Replaced, now).await?;
        return Ok(Gate::Closed);
    }
    let held = if limits.disabled()
        || matches!(goal_completion, super::goal_completion::Admission::Disabled)
    {
        Some((SystemDeferral::Disabled, now + 15 * MINUTE_MS, DEFERRED))
    } else if task.control == TaskControl::Paused {
        Some((SystemDeferral::Paused, now + MINUTE_MS, DEFERRED))
    } else if !enrolled(c, &me, &conversation).await? {
        Some((SystemDeferral::NotEnrolled, now + 5 * MINUTE_MS, DEFERRED))
    } else if facts.unavailable || !granted(c, &me, &conversation).await? {
        Some((
            SystemDeferral::ConversationUnavailable,
            now + 5 * MINUTE_MS,
            DEFERRED,
        ))
    } else if iteration == super::continuous::Admission::Held {
        Some((
            SystemDeferral::ConversationUnavailable,
            now + MINUTE_MS,
            DEFERRED,
        ))
    } else if facts.held_by_cut {
        // Until the cut's held inputs were released (after the cut turn's
        // resume) or passed over: admitted now, this turn would run ahead of
        // them and count as that resume. Nothing is spent of the caps.
        Some((
            SystemDeferral::ConversationUnavailable,
            now + CUT_RETRY_MS,
            DEFERRED_BY_CUT,
        ))
    } else {
        timers_paused(c, &me, &conversation, now)
            .await?
            .map(|until| {
                (
                    SystemDeferral::TimersPaused,
                    until.min(now + 15 * MINUTE_MS),
                    DEFERRED,
                )
            })
    };
    if let Some((deferral, retry, event)) = held {
        defer(c, &me, due, (deferral, event), retry.max(now + 1), now).await?;
        return Ok(Gate::Deferred);
    }
    // Both kinds of continuation share the owner's conversation limits.
    // Continuous work records a hold at the hop limit. Ordinary waits use
    // the existing direction request path.
    let continuous = iteration == super::continuous::Admission::Ready;
    if needs_direction(c, &me, task.id).await?
        || chain(c, &me, &conversation).await? >= i64::from(limits.max_hops)
    {
        if continuous {
            sqlx::query("UPDATE ledger_goal_iterations SET recovery_hold='continuous_conversation_hop_limit'
                WHERE owner_id=?1 AND (execution_id=?2 OR planning_id=?2)")
                .bind(&me).bind(&due.id).execute(&mut *c).await.map_err(unavailable)?;
            close(c, &me, due, SystemClosed::Replaced, now).await?;
            return Ok(Gate::Closed);
        }
        open_direction(
            c,
            &me,
            &task,
            &due.id,
            next_step(due.cause),
            limits.max_hops,
            None,
            None,
            now,
        )
        .await?;
        replace_by_direction(c, &me, due, now).await?;
        return Ok(Gate::Closed);
    }
    let deferral = if carried(c, &me, task.id).await? {
        Some((SystemDeferral::Carried, now + MINUTE_MS))
    } else if let Some(retry) = limited(c, &me, &conversation, now, &limits).await? {
        Some(retry)
    } else if facts.queue_full {
        Some((SystemDeferral::QueueFull, now + 30_000))
    } else if continuous
        && super::continuous::fuse::held(c, &me, &conversation, &due.id, now).await?
    {
        Some((SystemDeferral::NeedsDirection, now + 5_000))
    } else {
        None
    };
    if let Some((deferral, retry)) = deferral {
        defer(c, &me, due, (deferral, DEFERRED), retry.max(now + 1), now).await?;
        return Ok(Gate::Deferred);
    }
    Ok(Gate::Admit(MessageInput {
        client_message_id: format!("{SYSTEM_INPUT_KEY}{}", due.id),
        text: render(c, &me, due, &task, limits.max_hops).await?,
    }))
}

async fn close(c: &mut Conn, owner: &str, due: &Due, why: SystemClosed, now: i64) -> Result<()> {
    sqlx::query("UPDATE ledger_system_continuations SET state='cancelled',closed=?,deferral=NULL,retry_ms=NULL,updated_ms=? WHERE id=? AND state='scheduled'")
        .bind(why.as_str()).bind(now).bind(&due.id)
        .execute(&mut *c).await.map_err(unavailable)?;
    if due.cause == SystemCause::WaitElapsed {
        sqlx::query("UPDATE ledger_dependencies SET state='cancelled',updated_ms=? WHERE id=? AND state='waiting'")
            .bind(now).bind(&due.dependency)
            .execute(&mut *c).await.map_err(unavailable)?;
    }
    let event = match why {
        SystemClosed::OwnerStop => "continuation.system_stopped",
        _ => "continuation.system_cancelled",
    };
    let conversation = due.conversation.to_string();
    system_event(
        c,
        owner,
        &conversation,
        "continuation",
        &due.id,
        0,
        event,
        now,
    )
    .await
}

/// Closed in favour of the owner's direction request: never admitted later,
/// whatever the owner answers (his answer is his own input). A wait goes
/// with it.
async fn replace_by_direction(c: &mut Conn, owner: &str, due: &Due, now: i64) -> Result<()> {
    sqlx::query("UPDATE ledger_system_continuations SET state='superseded',closed='replaced',deferral=NULL,retry_ms=NULL,updated_ms=? WHERE id=? AND state='scheduled'")
        .bind(now).bind(&due.id)
        .execute(&mut *c).await.map_err(unavailable)?;
    sqlx::query("UPDATE ledger_dependencies SET state='superseded',updated_ms=? WHERE id=? AND kind='scheduled_time' AND state='waiting'")
        .bind(now).bind(&due.dependency)
        .execute(&mut *c).await.map_err(unavailable)?;
    let conversation = due.conversation.to_string();
    system_event(
        c,
        owner,
        &conversation,
        "continuation",
        &due.id,
        0,
        "continuation.system_replaced_by_direction",
        now,
    )
    .await
}

/// A deferral sets the retry time; an event marks only a new reason (a new
/// deferral, or the same one for another cause: its event differs from the
/// continuation's last one).
async fn defer(
    c: &mut Conn,
    owner: &str,
    due: &Due,
    (deferral, event): (SystemDeferral, &str),
    retry: i64,
    now: i64,
) -> Result<()> {
    sqlx::query("UPDATE ledger_system_continuations SET deferral=?,retry_ms=?,updated_ms=? WHERE id=? AND state='scheduled'")
        .bind(deferral.as_str()).bind(retry).bind(now).bind(&due.id)
        .execute(&mut *c).await.map_err(unavailable)?;
    let last: Option<String> = sqlx::query_scalar("SELECT event FROM ledger_events WHERE entity_id=? AND entity='continuation' AND owner_id=? ORDER BY sequence DESC LIMIT 1")
        .bind(&due.id).bind(owner)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    if due.deferral.as_deref() != Some(deferral.as_str()) || last.as_deref() != Some(event) {
        let conversation = due.conversation.to_string();
        system_event(
            c,
            owner,
            &conversation,
            "continuation",
            &due.id,
            0,
            event,
            now,
        )
        .await?;
    }
    Ok(())
}

/// The conversation still has its live agent grant (the agent's standing
/// access; a revoked grant keeps its row with `grant_hash` NULL).
pub(super) async fn granted(c: &mut Conn, owner: &str, conversation: &str) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_timer_grants WHERE owner_id=? AND conversation_id=? AND grant_hash IS NOT NULL)",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

/// The owner paused this conversation's timers: system continuations wait too.
pub(super) async fn timers_paused(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
) -> Result<Option<i64>> {
    sqlx::query_scalar("SELECT pause_until_ms FROM conversation_timer_pauses WHERE owner_id=? AND conversation_id=? AND pause_until_ms>?")
        .bind(owner).bind(conversation).bind(now)
        .fetch_optional(c).await.map_err(unavailable)
}

/// Another continuation of the task is already pending or queued: one
/// task never stacks competing queued turns (architecture 7.2).
async fn carried(c: &mut Conn, owner: &str, task: LedgerTaskId) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_continuations WHERE task_id=? AND owner_id=? AND state IN ('pending','queued'))")
        .bind(task.to_string()).bind(owner)
        .fetch_one(c).await.map_err(unavailable)
}

/// The hourly or daily cap of the conversation, with when it frees up. A
/// continuation passed over at a release cut never ran and is not counted.
async fn limited(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
    limits: &LedgerSystemLimits,
) -> Result<Option<(SystemDeferral, i64)>> {
    for (window, max, deferral) in [
        (HOUR_MS, limits.per_hour, SystemDeferral::HourlyLimit),
        (DAY_MS, limits.per_day, SystemDeferral::DailyLimit),
    ] {
        let (count, oldest): (i64, Option<i64>) = sqlx::query_as(&format!("SELECT count(*),min(s.admitted_ms) FROM ledger_system_continuations s WHERE s.owner_id=? AND s.conversation_id=? AND s.admitted_ms>? AND {RAN_OR_MAY_RUN}"))
            .bind(owner).bind(conversation).bind(now - window)
            .fetch_one(&mut *c).await.map_err(unavailable)?;
        if count >= i64::from(max) {
            return Ok(Some((deferral, oldest.unwrap_or(now) + window + 1)));
        }
    }
    Ok(None)
}
