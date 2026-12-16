//! One canonical read for the scoped snapshot endpoint and turn orientation.
//! The caller establishes the conversation scope before entering this helper.
use super::rows::{requests_with_answers, task, TASK_SELECT};
use super::work_contract::attention::VISIBLE_REQUEST;
use super::*;

const REQUEST_WINDOW_MS: i64 = 86_400_000;

pub(crate) async fn read(
    c: &mut Conn,
    owner: &str,
    conversation: &ConversationId,
    run: Option<Uuid>,
    input: Option<Uuid>,
    now: i64,
) -> Result<LedgerAgentSnapshot> {
    let here = conversation.to_string();
    let enrolled = enrolled(c, owner, &here).await?;
    let rows = sqlx::query(&format!("{TASK_SELECT} WHERE t.owner_id=? AND t.conversation_id=? AND t.lifecycle NOT IN ('completed','cancelled') ORDER BY t.priority DESC, t.number LIMIT ?"))
        .bind(owner).bind(&here).bind(i64::from(LEDGER_PAGE_MAX))
        .fetch_all(&mut *c).await.map_err(unavailable)?;
    let tasks = rows.iter().map(task).collect::<Result<Vec<_>>>()?;
    // Identical ordering to the agent API: unresolved requests precede the
    // recently resolved ones. Reading is never a request acknowledgement.
    let rows = sqlx::query(&format!(
        "SELECT r.* FROM ledger_requests r WHERE r.owner_id=? AND r.conversation_id=?
         AND (r.state IN ('open','response_received') OR r.updated_ms>=?)
         AND (r.state<>'open' OR {VISIBLE_REQUEST})
         ORDER BY r.state IN ('open','response_received') DESC, r.number DESC LIMIT ?"
    ))
    .bind(owner)
    .bind(&here)
    .bind(now - REQUEST_WINDOW_MS)
    .bind(i64::from(LEDGER_PAGE_MAX))
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let requests = requests_with_answers(c, owner, &rows).await?;
    let goals = super::goals::list(c, owner, &here, now).await?;
    let turn_dispositions = super::disposition::snapshot(c, owner, &here).await?;
    let current_work = match (run, input) {
        (Some(run), Some(input)) if enrolled => Some(
            super::current_work::read(c, owner, &here, run, input, now)
                .await
                .unwrap_or_else(|_| {
                    super::current_work::unavailable_state(conversation.0, run, input)
                }),
        ),
        _ => None,
    };
    Ok(LedgerAgentSnapshot {
        current_work,
        turn_dispositions,
        conversation_id: conversation.0,
        run_id: run,
        enrolled,
        goals_enabled: goals.goals_enabled,
        goals: goals.goals,
        goals_total: goals.total,
        input_message_id: input,
        tasks,
        requests,
        snapshot_sequence: event_sequence(c, owner).await?,
    })
}
