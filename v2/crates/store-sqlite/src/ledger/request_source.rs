//! Source-preserving request links and bounded conversation reads.
use super::command::Ctx;
use super::rows::{load_request, load_task, ref_of_request};
use super::*;

pub(super) async fn source(
    c: &mut Conn,
    request: &LedgerRequest,
    owner: &str,
) -> Result<Option<RequestSource>> {
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT source_kind,source_id,text_sha256 FROM ledger_request_sources
         WHERE request_id=? AND owner_id=? AND request_revision=?",
    )
    .bind(request.id.to_string())
    .bind(owner)
    .bind(request.revision)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    row.map(|(kind, id, digest)| {
        Ok(RequestSource {
            reference: RequestSourceRef {
                kind: match kind.as_str() {
                    "post" => RequestSourceKind::Post,
                    "result" => RequestSourceKind::Result,
                    "update" => RequestSourceKind::Update,
                    _ => return Err(ResourceError::Unavailable),
                },
                id: Uuid::parse_str(&id).map_err(unavailable)?,
            },
            request_revision: request.revision,
            text_sha256: digest,
        })
    })
    .transpose()
}

/// A canonical accepted-result source points to that exact transcript row,
/// including when the request was adopted during a later run.
pub(super) async fn question_anchor(
    c: &mut Conn,
    owner: &str,
    conversation: Uuid,
    source: &RequestSource,
) -> Result<Option<QuestionAnchor>> {
    if source.reference.kind != RequestSourceKind::Result {
        return Ok(None);
    }
    let sequence: Option<i64> = sqlx::query_scalar(
        "SELECT e.sequence FROM production_acceptances a JOIN events e
         ON e.id=a.event_id AND e.owner_id=a.owner_id AND e.conversation_id=a.conversation_id
         AND e.kind='execution_accepted' AND e.schema_version=9
         WHERE a.owner_id=? AND a.conversation_id=? AND a.completion_event_id=?",
    )
    .bind(owner)
    .bind(conversation.to_string())
    .bind(source.reference.id.to_string())
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    Ok(sequence.map(|acceptance_sequence| QuestionAnchor {
        completion_event_id: orkestr_v2_contracts::EventId(source.reference.id),
        acceptance_sequence,
    }))
}

/// Same visibility checks as the transcript's quote lookup. A removed result
/// or foreign-conversation reference is unavailable, never a text fallback.
pub(super) async fn text(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    reference: &RequestSourceRef,
) -> Result<Option<String>> {
    let owner_id = OwnerId(Uuid::parse_str(owner).map_err(unavailable)?);
    let conversation_id = ConversationId(Uuid::parse_str(conversation).map_err(unavailable)?);
    let value = match reference.kind {
        RequestSourceKind::Post => sqlx::query_scalar(
            "SELECT text FROM conversation_posts WHERE id=? AND owner_id=? AND conversation_id=?",
        )
        .bind(reference.id.to_string())
        .bind(owner)
        .bind(conversation)
        .fetch_optional(c)
        .await
        .map_err(unavailable)?,
        RequestSourceKind::Result => crate::production_runtime::accepted_quote(
            c,
            &owner_id,
            &conversation_id,
            &reference.id.to_string(),
        )
        .await
        .map_err(unavailable)?
        .flatten(),
        RequestSourceKind::Update => crate::production_runtime::update_quote(
            c,
            &owner_id,
            &conversation_id,
            &reference.id.to_string(),
        )
        .await
        .map_err(unavailable)?
        .flatten(),
    };
    Ok(value.filter(|text: &String| !text.trim().is_empty() && text.trim() != "NO_REPLY"))
}

pub(super) async fn attach(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &RequestAttachSource,
) -> Result<LedgerReceipt> {
    let request = load_request(c, &ctx.owner, command.request_id.0).await?;
    let conversation = request.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    super::command::check_revision(Some(command.expected_request_revision), request.revision)?;
    if matches!(ctx.caller, Caller::Agent { .. }) && request.asked_by_coordinator {
        return Err(ResourceError::NotFound);
    }
    let text = text(c, &ctx.owner, &conversation, &command.source)
        .await?
        .ok_or(ResourceError::Conflict(
            "ledger_question_source_unavailable",
        ))?;
    // Adoption links an actual asked question, not an arbitrary message chosen
    // by an agent. The complete original message remains in its source store.
    if !text.contains(&request.question)
        && !(command.source.kind == RequestSourceKind::Result
            && opening_question(&text, &request.short_ref, &request.question))
    {
        return Err(ResourceError::Conflict("ledger_question_not_in_source"));
    }
    let wanted = RequestSource {
        reference: command.source.clone(),
        request_revision: request.revision,
        text_sha256: crate::digest(&text),
    };
    if request.requires_historical_question_anchor()
        && !question_anchor(c, &ctx.owner, request.conversation_id, &wanted)
            .await?
            .is_some_and(|anchor| anchor.matches_historical_request(&request, &text))
    {
        return Err(ResourceError::Conflict("ledger_question_source_conflict"));
    }
    let prior = source(c, &request, &ctx.owner).await?;
    if prior.as_ref().is_some_and(|prior| prior != &wanted) {
        return Err(ResourceError::Conflict("ledger_question_source_changed"));
    }
    let mut changed = false;
    if let Some(task_id) = command.task_id {
        if request.task_id.is_some_and(|id| id != task_id) {
            return Err(ResourceError::Conflict("ledger_request_task_changed"));
        }
        if super::goals::is_goal_request(c, &request).await? {
            return Err(ResourceError::Conflict("ledger_goal_request_managed"));
        }
        let task = load_task(c, &ctx.owner, task_id.0).await?;
        if task.conversation_id != request.conversation_id {
            return Err(ResourceError::NotFound);
        }
        if request.state == RequestState::Open && task.lifecycle.is_closed() {
            return Err(ResourceError::Conflict("ledger_task_closed"));
        }
        if request.task_id.is_none() {
            // A task link changes where an answer continues. Source repair is
            // deliberately not an alternative to the owner's link_task path.
            return Err(ResourceError::Conflict(
                "ledger_request_link_requires_owner",
            ));
        }
    }
    if prior.is_none() {
        sqlx::query("INSERT INTO ledger_request_sources(request_id,owner_id,conversation_id,request_revision,source_kind,source_id,text_sha256,created_ms) VALUES(?,?,?,?,?,?,?,?)")
            .bind(request.id.to_string()).bind(&ctx.owner).bind(&conversation).bind(request.revision)
            .bind(wanted.reference.kind.as_str()).bind(wanted.reference.id.to_string())
            .bind(&wanted.text_sha256).bind(ctx.now).execute(&mut *c).await.map_err(unavailable)?;
        changed = true;
    }
    if changed {
        ctx.log()
            .append(
                c,
                &conversation,
                "request",
                &request.id.to_string(),
                request.revision,
                "request.source_attached",
            )
            .await?;
    }
    let mut receipt = ctx.receipt("request.attach_source");
    receipt.applied = changed;
    receipt.request = Some(ref_of_request(&request));
    receipt.note = Some(if changed {
        format!(
            "Question source {}:{}; no message sent",
            wanted.reference.kind.as_str(),
            wanted.reference.id
        )
    } else {
        "unchanged".into()
    });
    Ok(receipt)
}

impl Store {
    /// Fetch one request and its original question directly. This bounded read
    /// works even when the old source is outside the transcript's newest page.
    pub async fn ledger_request_context(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        id: LedgerRequestId,
    ) -> Result<RequestThreadContext> {
        let mut tx = self
            .owner_scope(credential, owner, conversation, false)
            .await?;
        let mut request = load_request(&mut tx, &owner.to_string(), id.0).await?;
        if request.conversation_id != conversation.0 {
            return Err(ResourceError::NotFound);
        }
        let source = source(&mut tx, &request, &owner.to_string()).await?;
        let source_text = match source.as_ref() {
            Some(source) => text(
                &mut tx,
                &owner.to_string(),
                &conversation.to_string(),
                &source.reference,
            )
            .await?
            .filter(|text| crate::digest(text) == source.text_sha256),
            None => None,
        };
        let (task_title, task_short_ref) = match request.task_id {
            Some(id) => {
                let task = load_task(&mut tx, &owner.to_string(), id.0).await?;
                (Some(task.title), Some(task.short_ref))
            }
            None => (None, None),
        };
        let goal_review: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT g.id,json_extract(g.state,'$.objective') FROM ledger_goal_proposals p
             JOIN ledger_goals g ON g.id=p.goal_id AND g.owner_id=? AND g.conversation_id=?
             WHERE p.request_id=?",
        )
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(id.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let goal_review = goal_review
            .map(|(id, current_objective)| -> Result<_> {
                Ok(GoalReview {
                    goal_id: LedgerGoalId(Uuid::parse_str(&id).map_err(unavailable)?),
                    current_objective,
                })
            })
            .transpose()?;
        request.answer = sqlx::query("SELECT r.* FROM ledger_responses r JOIN ledger_requests q ON q.answer_response_id=r.id AND q.owner_id=r.owner_id WHERE q.id=? AND q.owner_id=? AND r.request_id=q.id")
            .bind(id.to_string()).bind(owner.to_string())
            .fetch_optional(&mut *tx).await.map_err(unavailable)?
            .as_ref().map(super::rows::response).transpose()?;
        let mut item = NeedsYouRequest {
            request,
            task_title,
            task_short_ref,
            conversation_title: None,
            goal_review,
            source: source.clone(),
            question_anchor: None,
        };
        super::query::attach_question_anchors(
            &mut tx,
            &owner.to_string(),
            std::slice::from_mut(&mut item),
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(RequestThreadContext {
            item,
            source,
            source_text,
        })
    }
}
