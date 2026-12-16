//! Organization changes do not create new authority or repeat an approved
//! effect. Return the canonical request/decision without another continuation.
use super::*;

pub(super) async fn existing(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    here: &str,
    draft: &RequestOpen,
    coordinator: bool,
) -> Result<Option<LedgerReceipt>> {
    let candidates = sqlx::query(
        "SELECT * FROM ledger_requests WHERE owner_id=?1 AND conversation_id=?2
         AND kind=?3 AND request_key<>?4 AND coalesce(asked_by_coordinator,0)=?5
         AND (expires_ms IS NULL OR expires_ms>?6)
         AND ((question=?7 AND task_id IS ?8) OR (kind='approval' AND action_digest=?9))
         ORDER BY number DESC LIMIT 100",
    )
    .bind(&ctx.owner)
    .bind(here)
    .bind(draft.request_kind.as_str())
    .bind(&draft.request_key)
    .bind(coordinator)
    .bind(ctx.now)
    .bind(&draft.question)
    .bind(draft.task_id.map(|id| id.to_string()))
    .bind(draft.action.as_ref().map(|action| &action.digest))
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    for candidate in candidates {
        let request = rows::request(&candidate)?;
        if goals::is_goal_request(c, &request).await? {
            continue;
        }
        let mut receipt = ctx.receipt("request.open");
        receipt.request = Some(ref_of_request(&request));
        if same_request(&request, draft) && request.state.is_unresolved() {
            receipt.note = Some("existing_request".into());
            return Ok(Some(receipt));
        }
        if draft.request_kind != RequestKind::Approval
            && same_request(&request, draft)
            && matches!(
                request.state,
                RequestState::Satisfied | RequestState::Declined
            )
        {
            receipt.note = Some("existing_request_decision".into());
            return Ok(Some(receipt));
        }
        if draft.request_kind != RequestKind::Approval
            || !matches!(
                request.state,
                RequestState::Satisfied | RequestState::Declined
            )
            || request.action != draft.action
        {
            continue;
        }
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT a.id,a.value FROM ledger_responses a JOIN ledger_requests q
             ON q.answer_response_id=a.id AND q.owner_id=a.owner_id AND q.id=a.request_id
             WHERE q.owner_id=? AND q.id=? AND a.request_revision=q.revision
              AND a.actor='owner' AND a.validation='accepted'",
        )
        .bind(&ctx.owner)
        .bind(request.id.to_string())
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?;
        let Some((id, value)) = row else {
            continue;
        };
        let value: ResponseValue = serde_json::from_str(&value).map_err(unavailable)?;
        if !matches!(value, ResponseValue::Approval { action_digest, .. }
            if request.action.as_ref().is_some_and(|action| action.digest == action_digest))
        {
            continue;
        }
        receipt.response = Some(ResponseRef {
            id: LedgerResponseId(Uuid::parse_str(&id).map_err(unavailable)?),
            validation: ResponseValidation::Accepted,
        });
        receipt.note = Some("existing_exact_action_decision".into());
        return Ok(Some(receipt));
    }
    Ok(None)
}
