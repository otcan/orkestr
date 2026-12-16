use super::*;

pub(super) async fn check(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    request: &LedgerRequest,
    basis: &WorkAttentionBasis,
    since: i64,
) -> Result<()> {
    let here = request.conversation_id.to_string();
    let changed = match basis {
        WorkAttentionBasis::NewEvidence { receipt }
        | WorkAttentionBasis::ChangedCircumstance { receipt } => {
            let fact = work::receipt_event(c, &ctx.owner, &here, *receipt).await?;
            let related = match request.task_id {
                None => true,
                Some(task) if fact.entity_id == task.to_string() => true,
                Some(task) => sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM ledger_task_goal_links
                       WHERE owner_id=?1 AND task_id=?2 AND goal_id=?3)
                     OR EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=?1 AND task_id=?2 AND id=?3)",
                )
                .bind(&ctx.owner)
                .bind(task.to_string())
                .bind(&fact.entity_id)
                .fetch_one(&mut *c)
                .await
                .map_err(unavailable)?,
            };
            related && fact.occurred_ms > since
        }
        WorkAttentionBasis::OwnerRequest { message_id } => {
            let found = source::served_owner_message(c, ctx.caller, &here, *message_id).await?;
            let input = source::task_input(c, *message_id, &found)
                .await?
                .ok_or(source::NOT_OWNER)?;
            let source = request_source::source(c, request, &ctx.owner).await?;
            let quoted = input
                .context
                .as_ref()
                .and_then(crate::intake::ReplyContext::quote_ref);
            let targeted = bind::names_request(&input.text, &request.short_ref)
                || quoted.is_some_and(|quote| {
                    quote.is_own_reply
                        && !quote.unavailable
                        && source.as_ref().is_some_and(|source| {
                            quote.message_id.as_deref()
                                == Some(source.reference.id.to_string().as_str())
                        })
                });
            input.accepted_ms.is_some_and(|accepted| accepted > since)
                && targeted
                && asks_again(&input.text)
        }
    };
    if !changed {
        return Err(ResourceError::Conflict(
            "ledger_attention_no_material_change",
        ));
    }
    Ok(())
}

fn asks_again(text: &str) -> bool {
    let words = text.trim().to_lowercase();
    let words = words.strip_prefix("please ").unwrap_or(&words);
    ["revisit ", "reconsider ", "show ", "remind me ", "discuss "]
        .iter()
        .any(|prefix| words.starts_with(prefix))
}
