//! Publish the canonical question with its request in one transaction. The
//! existing conversation-post delivery journal owns WhatsApp retries.
use super::command::Ctx;
use super::rows::{load_request, ref_of_request};
use super::*;

pub(super) async fn publish(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &RequestPublish,
) -> Result<LedgerReceipt> {
    let conversation = match ctx.caller {
        Caller::Agent { conversation, .. } => conversation.to_string(),
        _ => return Err(ResourceError::Unauthorized),
    };
    ctx.enter(c, &conversation).await?;
    let mut prior_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_requests WHERE owner_id=? AND conversation_id=? AND request_key=?",
    )
    .bind(&ctx.owner)
    .bind(&conversation)
    .bind(&command.request.request_key)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let mut recovered = false;
    if prior_id.is_none() {
        if let Some(staged) = super::staged_question::reserved(
            c,
            &ctx.owner,
            &conversation,
            &command.request.request_key,
        )
        .await?
        {
            if staged.draft != command.request {
                return Err(ResourceError::Conflict("ledger_adoption_changes_request"));
            }
            let source = command.source.as_ref().ok_or(ResourceError::Conflict(
                "ledger_question_publication_pending",
            ))?;
            super::staged_question::recover(c, ctx, &conversation, &staged, source).await?;
            prior_id = Some(staged.id.to_string());
            recovered = true;
        }
    }
    let prior = match prior_id {
        Some(id) => {
            Some(load_request(c, &ctx.owner, Uuid::parse_str(&id).map_err(unavailable)?).await?)
        }
        None => None,
    };
    if let Some(request) = &prior {
        if command.source.is_some() && !super::request::same_request(request, &command.request) {
            // Adopting an old question is a provenance repair, never a new
            // question, revised draft, reopened request or erased answer.
            return Err(ResourceError::Conflict("ledger_adoption_changes_request"));
        }
        if command.source.is_none()
            && super::request_source::source(c, request, &ctx.owner)
                .await?
                .is_none()
        {
            return Err(ResourceError::Conflict(
                "ledger_existing_request_needs_source",
            ));
        }
    }
    let mut receipt = match prior
        .as_ref()
        .filter(|request| super::request::same_request(request, &command.request))
    {
        Some(request) => {
            // A retry or provenance repair of a completed task is still a
            // no-op. Do not send it through the task-open guard or relink work.
            let mut receipt = ctx.receipt("request.publish");
            receipt.request = Some(ref_of_request(request));
            receipt
        }
        None => super::request::open(c, ctx, &command.request).await?,
    };
    let id = receipt
        .request
        .as_ref()
        .ok_or(ResourceError::Unavailable)?
        .id;
    let request = load_request(c, &ctx.owner, id.0).await?;
    let existing = super::request_source::source(c, &request, &ctx.owner).await?;
    if command.source.is_some() && !super::request::same_request(&request, &command.request) {
        return Err(ResourceError::Conflict("ledger_adoption_changes_request"));
    }
    if command.source.is_none()
        && matches!(
            receipt.note.as_deref(),
            Some("existing_exact_action_decision" | "existing_request_decision")
        )
    {
        receipt.kind = "request.publish".into();
        return Ok(receipt);
    }
    if receipt.note.as_deref() == Some("existing_request")
        && command.source.is_none()
        && existing.is_none()
    {
        return Err(ResourceError::Conflict(
            "ledger_existing_request_needs_source",
        ));
    }
    let source = match (&command.source, &existing) {
        (Some(source), _) => source.clone(),
        (None, Some(source)) => source.reference.clone(),
        (None, None) => {
            let mut text = format!("{}: {}", request.short_ref, request.question);
            for value in [
                request.context.as_deref(),
                request.action.as_ref().map(|a| a.summary.as_str()),
            ]
            .into_iter()
            .flatten()
            {
                text.push_str("\n\n");
                text.push_str(value);
            }
            for option in &request.options {
                text.push_str(&format!("\n- {}: {}", option.key, option.label));
            }
            if let Some(recommended) = &request.recommended {
                text.push_str(&format!("\n\nRecommended: {recommended}"));
            }
            text.push_str(&format!("\n\nAfter your answer: {}", request.after_answer));
            if !orkestr_v2_contracts::valid_post_text(&text) {
                return Err(ResourceError::Invalid);
            }
            let archived: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM whatsapp_chat_provisions WHERE owner_id=? AND conversation_id=? AND archived=1)",
            ).bind(&ctx.owner).bind(&conversation).fetch_one(&mut *c).await.map_err(unavailable)?;
            if archived {
                return Err(ResourceError::Conflict("conversation_archived"));
            }
            let sequence: i64 =
                sqlx::query_scalar("SELECT sequence FROM conversations WHERE id=? AND owner_id=?")
                    .bind(&conversation)
                    .bind(&ctx.owner)
                    .fetch_one(&mut *c)
                    .await
                    .map_err(unavailable)?;
            let source_id = Uuid::new_v4();
            // A system-rendered question, not an owner input or a provider run.
            sqlx::query("INSERT INTO conversation_posts(id,owner_id,conversation_id,request_key,author,label,text,after_sequence,created_ms) VALUES(?,?,?,?,'agent','Task question',?,?,?)")
                .bind(source_id.to_string()).bind(&ctx.owner).bind(&conversation)
                .bind(format!("ledger-question:{id}:{}", request.revision)).bind(text)
                .bind(sequence).bind(ctx.now).execute(&mut *c).await.map_err(unavailable)?;
            RequestSourceRef {
                kind: RequestSourceKind::Post,
                id: source_id,
            }
        }
    };
    let linked = super::request_source::attach(
        c,
        ctx,
        &RequestAttachSource {
            request_id: id,
            expected_request_revision: request.revision,
            source,
            task_id: None,
        },
    )
    .await?;
    receipt.kind = "request.publish".into();
    receipt.applied |= linked.applied || recovered;
    receipt.note = Some(if !receipt.applied {
        receipt.note.clone().unwrap_or_else(|| "unchanged".into())
    } else if command.source.is_some() {
        "Existing question adopted; no message sent".into()
    } else {
        "Question recorded in the thread; delivery is owned by the conversation journal. Do not repeat the question in your reply.".into()
    });
    receipt.request = Some(ref_of_request(&request));
    Ok(receipt)
}
