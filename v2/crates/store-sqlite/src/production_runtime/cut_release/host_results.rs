//! ORK-919: append held host results after the next post-cut Deep input on
//! the original native session. The source fence would refuse a standalone
//! turn once the originating run stopped. Dispatch and carry commit together.
mod retirement;

use super::*;
use crate::production_runtime::capability::PROVIDER_INPUT_MAX;
use orkestr_v2_contracts::{MessageId, OwnerInputRetirementRequest};
use sqlx::sqlite::SqliteRow;

const REQUEST_PREFIX: &str = "automatic-host-result-";
const OPERATION: &str = "lower(substr(m.text,32,36))";
const NOTE: &str = "\n\n[Host tool results held during the release. Use these results to continue the existing task. The operations have already been attempted.]";
pub(in crate::production_runtime) const RETIREMENT_KEY: &str = "held-host-result:";
const OVERSIZE: &str = "held host result exceeds provider input limit";
const DUPLICATE: &str = "host result operation already dispatched";

// The reserved request key and operation header distinguish host results
// from other continuations and relayed notes. A v1_agent-authored note using
// both would also be treated as a host result. Human authors are excluded.
pub(in crate::production_runtime) const HOST_RESULT: &str = "
 m.request_key GLOB 'automatic-host-result-*'
 AND m.text GLOB 'Host tool result for operation ????????-????-????-????-????????????.*'
 AND length(replace(substr(m.text,32,36),'-',''))=32
 AND lower(replace(substr(m.text,32,36),'-','')) NOT GLOB '*[^0-9a-f]*'
 AND (a.author IS 'v1_agent' OR (a.author IS NULL AND f.message_id IS NOT NULL))";

const HOST_AUTHOR_JOINS: &str = "
 LEFT JOIN source_admission_fences f ON f.message_id=m.id
 LEFT JOIN message_authors a ON a.message_id=m.id";

const UNADMITTED: &str = "i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL";
const WAITING: &str = "i.state='queued' AND i.claimant_session_id IS NULL";

pub(in crate::production_runtime) async fn attach(
    tx: &mut SqliteConnection,
    run: &SqliteRow,
    mut text: String,
) -> Result<String> {
    let owner = run.get::<&str, _>("owner_id");
    let conversation = run.get::<&str, _>("conversation_id");
    let limit = super::super::continuation_groups::CONTINUATION_GROUP_MAX_INPUTS;
    let sql = format!(
        "SELECT i.event_id,i.sequence,i.state,m.id AS message_id,{OPERATION} AS operation,
            CASE WHEN length(CAST(m.text AS BLOB))<=?7 THEN m.text END AS body
         {}
         AND h.conversation_id=?1 AND b.owner_id=?2 AND b.through_scope_sequence<?3
           AND cut.state='cancelled' AND cut.session_id=?4
           AND cut.native_session_id=?5 AND cut.provider_kind=?6
           AND {WAITING} AND ({}) IS NULL AND h.scope_sequence>?8
         ORDER BY h.scope_sequence LIMIT ?9",
        retirement::held_results(),
        retirement::reason_sql(),
    );
    let mut after = 0;
    let mut attached = 0;
    while attached < limit {
        let rows = sqlx::query(&sql)
            .bind(conversation)
            .bind(owner)
            .bind(run.get::<i64, _>("scope_sequence"))
            .bind(run.get::<&str, _>("session_id"))
            .bind(run.get::<&str, _>("native_session_id"))
            .bind(run.get::<&str, _>("provider_kind"))
            .bind((PROVIDER_INPUT_MAX - NOTE.len() - 2) as i64)
            .bind(after)
            .bind(limit as i64)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        if rows.is_empty() {
            break;
        }
        for row in &rows {
            let event = row.get::<&str, _>("event_id");
            after = row.get("sequence");
            let Some(body) = row.get::<Option<&str>, _>("body") else {
                retire(tx, owner, conversation, row, OVERSIZE).await?;
                continue;
            };
            if !already_dispatched(tx, owner, conversation, row.get("operation")).await? {
                let heading = if attached == 0 { NOTE } else { "" };
                if text.len() + heading.len() + 2 + body.len() > PROVIDER_INPUT_MAX {
                    return Ok(text);
                }
                text.push_str(heading);
                text.push_str("\n\n");
                text.push_str(body);
                attached += 1;
            }
            // The one-shot provider capability and the original input's
            // consumption commit together, including same-batch aliases.
            sqlx::query(
                "UPDATE reasoning_inbox SET state='consumed',admitted_run_id=? WHERE event_id=?",
            )
            .bind(run.get::<&str, _>("id"))
            .bind(event)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            clear_hold_and_intent(tx, event).await?;
            if attached == limit {
                return Ok(text);
            }
        }
        if rows.len() < limit {
            break;
        }
    }
    Ok(text)
}

// DeliveryUnknown records issuance of the one-shot capability. Completion,
// cancellation and failure change the run state while preserving this fence.
async fn already_dispatched(
    tx: &mut SqliteConnection,
    owner: &str,
    conversation: &str,
    operation: &str,
) -> Result<bool> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM messages m
         JOIN reasoning_inbox i ON i.message_id=m.id
         JOIN production_runs d ON d.id=i.admitted_run_id
         {HOST_AUTHOR_JOINS}
         WHERE m.conversation_id=? AND m.owner_id=? AND i.state='consumed'
           AND d.dispatch_state='delivery_unknown' AND ({HOST_RESULT}) AND {OPERATION}=?)"
    ))
    .bind(conversation)
    .bind(owner)
    .bind(operation)
    .fetch_one(tx)
    .await
    .map_err(db)
}

/// A new request key can name an operation already dispatched in this chat.
/// Settle the alias before it can acquire its own window intent or inbox claim.
pub(crate) async fn retire_delivered_alias(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    request_key: &str,
    message: &MessageId,
) -> Result<bool> {
    if !request_key.starts_with(REQUEST_PREFIX) {
        return Ok(false);
    }
    let row = sqlx::query(&format!(
        "SELECT i.event_id,i.sequence,i.state,i.message_id,{OPERATION} AS operation FROM messages m
         JOIN reasoning_inbox i ON i.message_id=m.id {HOST_AUTHOR_JOINS}
         WHERE m.id=? AND m.owner_id=? AND m.conversation_id=?
           AND {WAITING} AND {UNADMITTED} AND ({HOST_RESULT})"
    ))
    .bind(message.to_string())
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(row) = row else { return Ok(false) };
    let (owner, conversation) = (owner.to_string(), conversation.to_string());
    if !already_dispatched(tx, &owner, &conversation, row.get("operation")).await? {
        return Ok(false);
    }
    retire(tx, &owner, &conversation, &row, DUPLICATE).await?;
    Ok(true)
}

async fn retire(
    tx: &mut SqliteConnection,
    owner: &str,
    conversation: &str,
    row: &SqliteRow,
    reason: &str,
) -> Result<()> {
    let event = row.get::<&str, _>("event_id");
    super::super::retired_inputs::retire_inbox_row(
        tx,
        &OwnerId(owner.parse().map_err(db)?),
        &ConversationId(conversation.parse().map_err(db)?),
        &MessageId(row.get::<&str, _>("message_id").parse().map_err(db)?),
        row,
        &OwnerInputRetirementRequest {
            request_key: format!("{RETIREMENT_KEY}{event}"),
            reason: reason.into(),
        },
    )
    .await?;
    clear_hold_and_intent(tx, event).await
}

async fn clear_hold_and_intent(tx: &mut SqliteConnection, event: &str) -> Result<()> {
    sqlx::query("DELETE FROM production_held_inputs WHERE event_id=?")
        .bind(event)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    sqlx::query("UPDATE execution_window_queue SET state='withdrawn',withdrawal='input_unavailable' WHERE event_id=? AND state='queued'")
        .bind(event)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    Ok(())
}
