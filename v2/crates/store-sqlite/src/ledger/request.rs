//! `request.open` and `request.cancel`.
//!
//! The stable `request_key` (unique per conversation) names one outstanding
//! need: an identical repeat is unchanged whatever its state; changed content
//! is a new revision that is open again, so answers to the old revision are
//! stale; another task is a conflict.
use super::command::Ctx;
use super::rows::{load_request, load_task, ref_of_request};
use super::*;

mod reuse;

pub(super) fn same_request(request: &LedgerRequest, command: &RequestOpen) -> bool {
    request.task_id == command.task_id
        && request.kind == command.request_kind
        && request.question == command.question
        && request.context == command.context
        && request.options == command.options
        && request.recommended == command.recommended
        && request.after_answer == command.after_answer
        && request.blocking == command.blocking
        && request.action == command.action
        && request.expires_ms == command.expires_ms
}

fn options_json(command: &RequestOpen) -> Result<Option<String>> {
    if command.options.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(&command.options)
        .map(Some)
        .map_err(unavailable)
}

pub(super) async fn open(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &RequestOpen,
) -> Result<LedgerReceipt> {
    open_with_delivery(c, ctx, command, RequestDelivery::InReply).await
}

pub(super) async fn open_with_delivery(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &RequestOpen,
    delivery: RequestDelivery,
) -> Result<LedgerReceipt> {
    if super::request_adoption::reserved_key(&command.request_key) {
        return Err(ResourceError::Conflict(
            "ledger_question_source_key_reserved",
        ));
    }
    let (conversation, run, coordinator) = match ctx.caller {
        Caller::Agent {
            conversation,
            run_id,
            ..
        } => (conversation, Some(run_id.to_string()), false),
        Caller::Coordinator { conversation, .. } => (conversation, None, true),
        Caller::Owner { .. } => return Err(ResourceError::Invalid),
    };
    let conversation = conversation.to_string();
    let coordinator_key = super::coordinator::scoped_key(&command.request_key);
    match (coordinator, coordinator_key) {
        (true, false) => return Err(ResourceError::Conflict("ledger_coordinator_key_required")),
        (false, true) => return Err(ResourceError::Conflict("ledger_coordinator_key_reserved")),
        _ => {}
    }
    ctx.enter(c, &conversation).await?;
    if let Some(task) = command.task_id {
        let task = load_task(c, &ctx.owner, task.0).await?;
        if task.conversation_id.to_string() != conversation {
            return Err(ResourceError::NotFound);
        }
        if task.lifecycle.is_closed() {
            return Err(ResourceError::Conflict("ledger_task_closed"));
        }
    }
    let mut receipt = ctx.receipt("request.open");
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_requests WHERE owner_id=? AND conversation_id=? AND request_key=?",
    )
    .bind(&ctx.owner)
    .bind(&conversation)
    .bind(&command.request_key)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let (action_digest, action_summary) = match &command.action {
        Some(action) => (Some(&action.digest), Some(&action.summary)),
        None => (None, None),
    };
    let id = match existing {
        None => {
            if super::staged_question::reserved(c, &ctx.owner, &conversation, &command.request_key)
                .await?
                .is_some()
            {
                return Err(ResourceError::Conflict(
                    "ledger_question_publication_pending",
                ));
            }
            if let Some(receipt) =
                reuse::existing(c, ctx, &conversation, command, coordinator).await?
            {
                return Ok(receipt);
            }
            let id = Uuid::new_v4();
            let number = next_number(c, true, &ctx.owner).await?;
            insert_new(
                c,
                ctx,
                command,
                &NewRequest {
                    id: LedgerRequestId(id),
                    number,
                    conversation: &conversation,
                    run: run.as_deref(),
                    coordinator,
                    delivery,
                },
            )
            .await?;
            receipt.applied = true;
            id
        }
        Some(existing) => {
            let id = Uuid::parse_str(&existing).map_err(unavailable)?;
            let request = load_request(c, &ctx.owner, id).await?;
            if super::goals::is_goal_request(c, &request).await? {
                return Err(ResourceError::Conflict("ledger_goal_request_managed"));
            }
            if request.asked_by_coordinator != coordinator {
                return Err(ResourceError::Conflict("ledger_request_origin_conflict"));
            }
            if same_request(&request, command) {
                receipt.note = Some("unchanged".into());
            } else if request.task_id != command.task_id {
                return Err(ResourceError::Conflict("ledger_request_task_changed"));
            } else {
                // A genuinely changed requirement: a new revision, open again.
                work_contract::attention::before_revision(c, &ctx.owner, &request).await?;
                sqlx::query("UPDATE ledger_requests SET kind=?,question=?,context=?,options=?,recommended=?,after_answer=?,blocking=?,action_digest=?,action_summary=?,expires_ms=?,state='open',revision=revision+1,delivery=?,opened_run_id=?,answer_response_id=NULL,updated_ms=? WHERE id=?")
                    .bind(command.request_kind.as_str()).bind(&command.question).bind(&command.context).bind(options_json(command)?)
                    .bind(&command.recommended).bind(&command.after_answer).bind(command.blocking).bind(action_digest)
                    .bind(action_summary).bind(command.expires_ms).bind(delivery.as_str()).bind(&run)
                    .bind(ctx.now).bind(id.to_string())
                    .execute(&mut *c).await.map_err(unavailable)?;
                ctx.log()
                    .append(
                        c,
                        &conversation,
                        "request",
                        &id.to_string(),
                        request.revision + 1,
                        "request.revised",
                    )
                    .await?;
                receipt.applied = true;
            }
            id
        }
    };
    if let Some(task) = command.task_id {
        ctx.link(c, task).await?;
    }
    let request = load_request(c, &ctx.owner, id).await?;
    receipt.request = Some(ref_of_request(&request));
    Ok(receipt)
}

struct NewRequest<'a> {
    id: LedgerRequestId,
    number: i64,
    conversation: &'a str,
    run: Option<&'a str>,
    coordinator: bool,
    delivery: RequestDelivery,
}

async fn insert_new(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &RequestOpen,
    row: &NewRequest<'_>,
) -> Result<()> {
    let (action_digest, action_summary) = match &command.action {
        Some(action) => (Some(&action.digest), Some(&action.summary)),
        None => (None, None),
    };
    sqlx::query("INSERT INTO ledger_requests(id,owner_id,conversation_id,task_id,number,request_key,kind,question,context,options,recommended,after_answer,blocking,action_digest,action_summary,state,revision,delivery,opened_run_id,expires_ms,created_ms,updated_ms,asked_by_coordinator) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'open',1,?,?,?,?,?,?)")
                .bind(row.id.to_string()).bind(&ctx.owner).bind(row.conversation).bind(command.task_id.map(|t| t.to_string()))
                .bind(row.number).bind(&command.request_key).bind(command.request_kind.as_str()).bind(&command.question)
                .bind(&command.context).bind(options_json(command)?).bind(&command.recommended).bind(&command.after_answer)
                .bind(command.blocking).bind(action_digest).bind(action_summary).bind(row.delivery.as_str())
                .bind(row.run).bind(command.expires_ms).bind(ctx.now).bind(ctx.now).bind(row.coordinator.then_some(true))
                .execute(&mut *c).await.map_err(unavailable)?;
    ctx.log()
        .append(
            c,
            row.conversation,
            "request",
            &row.id.to_string(),
            1,
            "request.opened",
        )
        .await?;
    Ok(())
}

pub(super) async fn publish_staged(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    question: &StagedQuestion,
) -> Result<()> {
    let run = question.run_id.to_string();
    insert_new(
        c,
        ctx,
        &question.draft,
        &NewRequest {
            id: question.id,
            number: question.number,
            conversation,
            run: Some(&run),
            coordinator: false,
            delivery: RequestDelivery::InReply,
        },
    )
    .await
}

pub(super) async fn insert_adopted(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    draft: &RequestOpen,
    conversation: &str,
    run: &str,
) -> Result<LedgerRequestId> {
    let id = LedgerRequestId(Uuid::new_v4());
    let number = next_number(c, true, &ctx.owner).await?;
    insert_new(
        c,
        ctx,
        draft,
        &NewRequest {
            id,
            number,
            conversation,
            run: Some(run),
            coordinator: false,
            delivery: RequestDelivery::WebOnly,
        },
    )
    .await?;
    Ok(id)
}

/// Verify the immutable source for this revision, with legacy reply fallback.
pub(super) async fn source_matches(
    c: &mut Conn,
    owner: &str,
    request: &LedgerRequest,
    expected: Option<&QuestionAnchor>,
) -> Result<bool> {
    let source = super::request_source::source(c, request, owner).await?;
    if let Some(source) = source.as_ref() {
        // A later adoption can point to an older run. The canonical source,
        // owner/conversation scope and current revision are authoritative.
        let Some(text) = super::request_source::text(
            c,
            owner,
            &request.conversation_id.to_string(),
            &source.reference,
        )
        .await?
        else {
            return Ok(false);
        };
        if crate::digest(&text) != source.text_sha256
            || !(text.contains(&request.question)
                || opening_question(&text, &request.short_ref, &request.question))
        {
            return Ok(false);
        }
        return match source.reference.kind {
            RequestSourceKind::Result => {
                let anchor = super::request_source::question_anchor(
                    c,
                    owner,
                    request.conversation_id,
                    source,
                )
                .await?;
                Ok(expected.is_some()
                    && anchor.as_ref() == expected
                    && (!request.requires_historical_question_anchor()
                        || anchor.as_ref().is_some_and(|anchor| {
                            anchor.matches_historical_request(request, &text)
                        })))
            }
            RequestSourceKind::Post | RequestSourceKind::Update => {
                Ok(!request.requires_historical_question_anchor() && expected.is_none())
            }
        };
    }
    if request.delivery == RequestDelivery::WebOnly
        && !request.requires_historical_question_anchor()
    {
        return Ok(expected.is_none());
    }
    let (RequestDelivery::InReply | RequestDelivery::WebOnly, Some(run), Some(expected)) =
        (request.delivery, request.opened_run_id, expected)
    else {
        return Ok(false);
    };
    let sources = crate::production_runtime::accepted_question_sources(c, owner, &[run])
        .await
        .map_err(unavailable)?;
    Ok(sources
        .get(&run)
        .is_some_and(|(conversation, anchor, text)| {
            *conversation == request.conversation_id
                && anchor == expected
                && match request.delivery {
                    RequestDelivery::InReply => {
                        opening_question(text, &request.short_ref, &request.question)
                    }
                    RequestDelivery::WebOnly => anchor.matches_historical_request(request, text),
                    _ => false,
                }
        }))
}

pub(super) async fn cancel(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &RequestCancel,
) -> Result<LedgerReceipt> {
    let request = load_request(c, &ctx.owner, command.request_id.0).await?;
    let conversation = request.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    if !ctx.caller.is_owner() && super::goals::is_goal_request(c, &request).await? {
        return Err(ResourceError::Conflict("ledger_goal_request_managed"));
    }
    match ctx.caller {
        Caller::Coordinator { .. } if !request.asked_by_coordinator => {
            return Err(ResourceError::NotFound)
        }
        Caller::Agent { .. } if request.asked_by_coordinator => {
            return Err(ResourceError::NotFound)
        }
        _ => {}
    }
    if request.state != RequestState::Cancelled {
        super::command::check_revision(command.expected_request_revision, request.revision)?;
    }
    let mut receipt = ctx.receipt("request.cancel");
    if request.state.is_unresolved() {
        sqlx::query("UPDATE ledger_requests SET state='cancelled',updated_ms=? WHERE id=?")
            .bind(ctx.now)
            .bind(request.id.to_string())
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        let id = request.id.to_string();
        ctx.log()
            .append(
                c,
                &conversation,
                "request",
                &id,
                request.revision,
                "request.cancelled",
            )
            .await?;
        receipt.applied = true;
    } else {
        receipt.note = Some(format!("request_{}", request.state.as_str()));
    }
    if let Some(task) = request.task_id {
        ctx.link(c, task).await?;
    }
    let request = load_request(c, &ctx.owner, request.id.0).await?;
    receipt.request = Some(ref_of_request(&request));
    Ok(receipt)
}
