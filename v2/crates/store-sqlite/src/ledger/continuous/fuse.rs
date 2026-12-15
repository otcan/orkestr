//! An abnormal burst needs one explicit owner reply. The existing due
//! continuation parks in place and the ledger records one alert per trip.
use super::*;
use crate::ledger::system_limits::RAN_OR_MAY_RUN;

const HOURLY: &str = "continuation.continuous_fuse_hour";
const DAILY: &str = "continuation.continuous_fuse_day";
const RESUMED: &str = "continuation.continuous_fuse_resumed";
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const HOURLY_MAX: i64 = 8;
pub(in crate::ledger) const HOLD: &str = "continuous_safety_fuse";

#[derive(sqlx::FromRow)]
struct Alert {
    event: String,
    entity_revision: i64,
    command_id: String,
}

async fn alert(c: &mut Conn, owner: &str, id: &str) -> Result<Option<Alert>> {
    sqlx::query_as(
        "SELECT event,entity_revision,command_id FROM ledger_events
         WHERE owner_id=?1 AND entity_id=?2 AND event IN (?3,?4)
           AND NOT EXISTS(SELECT 1 FROM ledger_events WHERE owner_id=?1 AND entity_id=?2 AND event=?5)",
    ).bind(owner).bind(id).bind(HOURLY).bind(DAILY).bind(RESUMED)
        .fetch_optional(c).await.map_err(unavailable)
}

pub(in crate::ledger) async fn held(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    id: &str,
    now: i64,
) -> Result<bool> {
    if let Some(tripped) = alert(c, owner, id).await? {
        let cut: i64 = tripped.command_id.parse().map_err(unavailable)?;
        let messages: Vec<String> = sqlx::query_scalar(
            "SELECT m.id FROM messages m JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
             WHERE m.owner_id=?1 AND m.conversation_id=?2 AND m.sequence>?3
               AND m.actor_kind='owner' AND instr(lower(m.text),'continue')>0
               AND NOT EXISTS(SELECT 1 FROM message_retries r WHERE r.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM owner_input_retirements r WHERE r.message_id=m.id)
             ORDER BY m.sequence",
        ).bind(owner).bind(conversation).bind(cut).fetch_all(&mut *c).await.map_err(unavailable)?;
        for message in messages {
            let id_of_reply = message.parse().map_err(unavailable)?;
            let found =
                super::super::source::owner_message(c, owner, conversation, id_of_reply).await?;
            let reply = super::super::source::task_input(c, id_of_reply, &found)
                .await?
                .filter(|input| input.text.trim().eq_ignore_ascii_case("continue"));
            if let Some(reply) = reply {
                Log {
                    owner,
                    actor: LedgerActor::Owner,
                    channel: reply.channel,
                    command_id: &message,
                    now,
                }
                .append(c, conversation, "continuation", id, 0, RESUMED)
                .await?;
                return Ok(false);
            }
        }
        return Ok(true);
    }

    let (hour, day): (i64, i64) = sqlx::query_as(&format!(
        "WITH goal AS (SELECT goal_id FROM ledger_goal_iterations
           WHERE owner_id=?1 AND (execution_id=?2 OR planning_id=?2)),
         reset AS (SELECT coalesce(max(e.occurred_ms),0) AS at FROM ledger_events e
           JOIN ledger_goal_iterations i ON i.owner_id=e.owner_id
             AND e.entity_id IN (i.execution_id,i.planning_id)
           JOIN goal ON goal.goal_id=i.goal_id WHERE e.owner_id=?1 AND e.event=?5)
         SELECT count(*) FILTER(WHERE s.admitted_ms>?3),count(*)
         FROM ledger_goal_iterations i JOIN goal ON goal.goal_id=i.goal_id
         JOIN ledger_system_continuations s ON s.id=i.execution_id AND s.owner_id=i.owner_id
         WHERE i.owner_id=?1 AND s.state='admitted'
           AND s.admitted_ms>max(?4,(SELECT at FROM reset)) AND {RAN_OR_MAY_RUN}",
    ))
    .bind(owner)
    .bind(id)
    .bind(now - HOUR_MS)
    .bind(now - DAY_MS)
    .bind(RESUMED)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let (event, count) = if hour >= HOURLY_MAX {
        (HOURLY, hour)
    } else if day >= i64::from(CONTINUOUS_MAX_WAKES) {
        (DAILY, day)
    } else {
        return Ok(false);
    };
    let watermark: i64 =
        sqlx::query_scalar("SELECT sequence FROM conversations WHERE owner_id=? AND id=?")
            .bind(owner)
            .bind(conversation)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
    Log {
        owner,
        actor: LedgerActor::System,
        channel: LedgerChannel::System,
        command_id: &watermark.to_string(),
        now,
    }
    .append(c, conversation, "continuation", id, count, event)
    .await?;
    Ok(true)
}

pub(super) async fn notice(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    id: &str,
) -> Result<Option<String>> {
    let Some(alert) = alert(c, owner, id).await? else {
        return Ok(None);
    };
    let thread: String = sqlx::query_scalar(
        "SELECT name FROM conversation_directory WHERE owner_id=? AND conversation_id=?",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    let thread = thread.split_whitespace().collect::<Vec<_>>().join(" ");
    let window = if alert.event == HOURLY {
        "60 minutes"
    } else {
        "24 hours"
    };
    Ok(Some(format!(
        "Continuous work paused for {thread}: {} follow-ups in {window}. Reply “continue” in this thread.",
        alert.entity_revision,
    )))
}
