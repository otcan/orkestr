//! Owner repair of an existing request's missing task link.
use super::{
    command::{check_revision, Ctx},
    rows::{load_request, load_task, ref_of_request, ref_of_task},
    *,
};

#[cfg(test)]
#[path = "request_link_source_tests.rs"]
mod source_tests;
#[cfg(test)]
#[path = "request_link_tests.rs"]
mod tests;

pub(super) async fn link(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &RequestLinkTask,
) -> Result<LedgerReceipt> {
    let mut request = load_request(c, &ctx.owner, command.request_id.0).await?;
    let task = load_task(c, &ctx.owner, command.task_id.0).await?;
    if task.conversation_id != request.conversation_id {
        return Err(ResourceError::NotFound);
    }
    let conversation = request.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    check_revision(Some(command.expected_request_revision), request.revision)?;
    check_revision(Some(command.expected_task_revision), task.revision)?;
    if request.state != RequestState::Open
        || request.expires_ms.is_some_and(|expires| expires <= ctx.now)
        || task.lifecycle.is_closed()
        || goals::is_goal_request(c, &request).await?
        || !matches!(
            request.kind,
            RequestKind::Approval | RequestKind::Information | RequestKind::Choice
        )
    {
        return Err(ResourceError::Conflict("ledger_request_link_unavailable"));
    }
    if request.action.as_ref().map(|action| &action.digest)
        != command.expected_action_digest.as_ref()
    {
        return Err(ResourceError::Conflict(
            "ledger_request_link_action_changed",
        ));
    }
    if request.task_id.is_some_and(|linked| linked != task.id) {
        return Err(ResourceError::Conflict("ledger_request_task_changed"));
    }
    let source = super::request_source::source(c, &request, &ctx.owner).await?;
    if !super::request::source_matches(c, &ctx.owner, &request, command.source.as_ref()).await? {
        return Err(ResourceError::Conflict(
            "ledger_request_link_source_unverified",
        ));
    }
    let mut receipt = ctx.receipt("request.link_task");
    receipt.task = Some(ref_of_task(&task));
    if request.task_id.is_some() {
        receipt.request = Some(ref_of_request(&request));
        receipt.note = Some("unchanged".into());
        return Ok(receipt);
    }
    // The link changes where a future answer continues. A response must
    // explicitly target this revision even though its action digest stays.
    request.revision = sqlx::query_scalar(
        "UPDATE ledger_requests SET task_id=?,revision=revision+1,updated_ms=?
         WHERE owner_id=? AND conversation_id=? AND id=? AND revision=?
           AND state='open' AND task_id IS NULL
         RETURNING revision",
    )
    .bind(task.id.to_string())
    .bind(ctx.now)
    .bind(&ctx.owner)
    .bind(&conversation)
    .bind(request.id.to_string())
    .bind(request.revision)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::Conflict("ledger_request_task_changed"))?;
    if let Some(source) = source {
        // Linking changes continuation scope, not the asked question. Carry
        // its verified immutable source into the new explicit-answer revision.
        sqlx::query("INSERT INTO ledger_request_sources(request_id,owner_id,conversation_id,request_revision,source_kind,source_id,text_sha256,created_ms) VALUES(?,?,?,?,?,?,?,?)")
            .bind(request.id.to_string()).bind(&ctx.owner).bind(&conversation)
            .bind(request.revision).bind(source.reference.kind.as_str())
            .bind(source.reference.id.to_string()).bind(source.text_sha256).bind(ctx.now)
            .execute(&mut *c).await.map_err(unavailable)?;
    }
    ctx.log()
        .append(
            c,
            &conversation,
            "request",
            &request.id.to_string(),
            request.revision,
            "request.revised",
        )
        .await?;
    receipt.request = Some(ref_of_request(&request));
    receipt.applied = true;
    Ok(receipt)
}
