//! Revision-scoped communication state. Request authority and answers stay in
//! their canonical records; the existing post journal owns actual delivery.
use super::*;

mod basis;

/// Use on routine request lists before paging. Focused reads retain access to
/// the original revision so an agent can verify an explicit resurfacing basis.
pub(in crate::ledger) const VISIBLE_REQUEST: &str =
    "NOT (r.blocking=0 AND EXISTS(SELECT 1 FROM ledger_work_attention a
      WHERE a.owner_id=r.owner_id AND a.request_id=r.id AND a.request_revision=r.revision
        AND a.dormant_ms IS NOT NULL))";

type AttentionRow = (Option<String>, Option<String>, Option<i64>, Option<i64>);

pub(in crate::ledger) async fn read(
    c: &mut Conn,
    owner: &str,
    request: &LedgerRequest,
) -> Result<Option<WorkAttention>> {
    let row: Option<AttentionRow> = sqlx::query_as(
        "SELECT affected_action,resurface_when,dormant_ms,resurfaced_ms FROM ledger_work_attention
         WHERE owner_id=? AND request_id=? AND request_revision=?",
    )
    .bind(owner)
    .bind(request.id.to_string())
    .bind(request.revision)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let presentation = presentation(c, owner, request).await?;
    if row.is_none() && presentation.is_none() {
        return Ok(None);
    }
    let (affected_action, resurface_when, dormant_ms, resurfaced_ms) = row.unwrap_or_default();
    Ok(Some(WorkAttention {
        affected_action,
        resurface_when,
        dormant: dormant_ms.is_some(),
        presentation,
        resurfaced_ms,
    }))
}

async fn presentation(
    c: &mut Conn,
    owner: &str,
    request: &LedgerRequest,
) -> Result<Option<WorkPresentation>> {
    let Some(source) = request_source::source(c, request, owner).await? else {
        return Ok(None);
    };
    let (recorded_ms, delivery_recorded_ms): (i64, Option<i64>) = sqlx::query_as(
        "SELECT s.created_ms,p.delivered_ms FROM ledger_request_sources s
         LEFT JOIN conversation_posts p ON s.source_kind='post' AND p.id=s.source_id
          AND p.owner_id=s.owner_id AND p.conversation_id=s.conversation_id
         WHERE s.owner_id=? AND s.request_id=? AND s.request_revision=?",
    )
    .bind(owner)
    .bind(request.id.to_string())
    .bind(request.revision)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    Ok(Some(WorkPresentation {
        source,
        recorded_ms,
        delivery_recorded_ms,
    }))
}

pub(in crate::ledger) async fn change(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    request: &LedgerRequest,
    change: &WorkAttentionChange,
) -> Result<bool> {
    let current = read(c, &ctx.owner, request)
        .await?
        .ok_or(ResourceError::Conflict("ledger_attention_not_presented"))?;
    if current.presentation.is_none() {
        return Err(ResourceError::Conflict("ledger_attention_not_presented"));
    }
    let id = request.id.to_string();
    match change {
        WorkAttentionChange::Dormant if current.dormant => return Ok(false),
        WorkAttentionChange::Dormant => {
            sqlx::query(
                "INSERT INTO ledger_work_attention(owner_id,request_id,request_revision,dormant_ms)
               VALUES(?,?,?,?) ON CONFLICT(owner_id,request_id,request_revision)
               DO UPDATE SET dormant_ms=excluded.dormant_ms",
            )
            .bind(&ctx.owner)
            .bind(&id)
            .bind(request.revision)
            .bind(ctx.now)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        }
        WorkAttentionChange::Resurface { .. } if !current.dormant => return Ok(false),
        WorkAttentionChange::Resurface { basis, .. } => {
            let since: i64 = sqlx::query_scalar(
                "SELECT dormant_ms FROM ledger_work_attention
                 WHERE owner_id=? AND request_id=? AND request_revision=?",
            )
            .bind(&ctx.owner)
            .bind(&id)
            .bind(request.revision)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
            basis::check(c, ctx, request, basis, since).await?;
            sqlx::query(
                "UPDATE ledger_work_attention SET dormant_ms=NULL,resurfaced_ms=?,resurface_basis=?
               WHERE owner_id=? AND request_id=? AND request_revision=?",
            )
            .bind(ctx.now)
            .bind(serde_json::to_string(change).map_err(unavailable)?)
            .bind(&ctx.owner)
            .bind(&id)
            .bind(request.revision)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        }
    }
    Ok(true)
}

/// Cosmetic edits cannot silently turn an ignored suggestion into a new ask.
pub(in crate::ledger) async fn before_revision(
    c: &mut Conn,
    owner: &str,
    request: &LedgerRequest,
) -> Result<()> {
    if read(c, owner, request)
        .await?
        .is_some_and(|row| row.dormant)
    {
        return Err(ResourceError::Conflict("ledger_attention_dormant"));
    }
    Ok(())
}

/// Called after trusted owner intake and response binding in the same writer.
/// Ignored optional decisions can become quiet. Information reminders keep
/// their visibility until a scoped answer or a separate attention action.
pub(crate) async fn on_owner_input(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    message: Uuid,
) -> Result<()> {
    if !enrolled(c, owner, conversation).await? {
        return Ok(());
    }
    let found = source::owner_message(c, owner, conversation, message).await?;
    let Some(input) = source::task_input(c, message, &found).await? else {
        return Ok(());
    };
    let Some(accepted) = input.accepted_ms else {
        return Ok(());
    };
    let requests: Vec<(String, i64)> = sqlx::query_as(
        "SELECT r.id,r.revision FROM ledger_requests r
         JOIN ledger_request_sources s ON s.owner_id=r.owner_id AND s.request_id=r.id
          AND s.request_revision=r.revision
         LEFT JOIN ledger_work_attention a ON a.owner_id=r.owner_id AND a.request_id=r.id
          AND a.request_revision=r.revision
         WHERE r.owner_id=?1 AND r.conversation_id=?2 AND r.state='open' AND r.blocking=0
          AND r.kind<>'information'
          AND (r.expires_ms IS NULL OR r.expires_ms>?3)
          AND coalesce(a.resurfaced_ms,s.created_ms)<?3 AND a.dormant_ms IS NULL
          AND NOT EXISTS(SELECT 1 FROM ledger_responses answer WHERE answer.owner_id=r.owner_id
            AND answer.request_id=r.id AND answer.source_message_id=?4)
          AND NOT EXISTS(SELECT 1 FROM ledger_message_links link WHERE link.owner_id=r.owner_id
            AND link.message_id=?4 AND (link.request_id=r.id
              OR (link.binding='ambiguous' AND link.request_id IS NULL)))",
    )
    .bind(owner)
    .bind(conversation)
    .bind(accepted)
    .bind(message.to_string())
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let command = format!("attention:{message}");
    let log = Log {
        owner,
        actor: LedgerActor::System,
        channel: input.channel,
        command_id: &command,
        now: accepted,
    };
    for (request, revision) in requests {
        sqlx::query(
            "INSERT INTO ledger_work_attention(owner_id,request_id,request_revision,dormant_ms)
           VALUES(?,?,?,?) ON CONFLICT(owner_id,request_id,request_revision)
           DO UPDATE SET dormant_ms=excluded.dormant_ms",
        )
        .bind(owner)
        .bind(&request)
        .bind(revision)
        .bind(accepted)
        .execute(&mut *c)
        .await
        .map_err(unavailable)?;
        log.append(
            c,
            conversation,
            "request",
            &request,
            revision,
            "request.dormant",
        )
        .await?;
    }
    Ok(())
}
