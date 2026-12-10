use super::*;
use crate::ledger::rows;
use sqlx::Row;

const REQUEST_PREFIX: &str = "goal-direction:";

pub(in crate::ledger) async fn is_goal_request(
    c: &mut Conn,
    request: &LedgerRequest,
) -> Result<bool> {
    if !request.request_key.starts_with(REQUEST_PREFIX) {
        return Ok(false);
    }
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_goal_proposals WHERE request_id=?)")
        .bind(request.id.to_string())
        .fetch_one(c)
        .await
        .map_err(unavailable)
}

pub(super) async fn latest(
    c: &mut Conn,
    owner: &str,
    id: LedgerGoalId,
) -> Result<Option<LedgerRequest>> {
    sqlx::query(
        "SELECT r.* FROM ledger_goal_proposals p JOIN ledger_requests r ON r.id=p.request_id
         WHERE p.goal_id=? AND r.owner_id=? ORDER BY r.number DESC LIMIT 1",
    )
    .bind(id.to_string())
    .bind(owner)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?
    .as_ref()
    .map(rows::request)
    .transpose()
}

pub(in crate::ledger) async fn propose(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &GoalPropose,
) -> Result<LedgerReceipt> {
    let conversation = agent_conversation(ctx)?;
    let stored = goal(c, &ctx.owner, &conversation, cmd.goal_id)
        .await?
        .ok_or(ResourceError::NotFound)?;
    let state = stored.state()?;
    let mut receipt = ctx.receipt("goal.propose");
    let last = sqlx::query(
        "SELECT r.*,p.objective AS proposed_objective,p.recommendation AS proposed_recommendation
         FROM ledger_goal_proposals p JOIN ledger_requests r ON r.id=p.request_id
         WHERE p.goal_id=? AND r.owner_id=? ORDER BY r.number DESC LIMIT 1",
    )
    .bind(&stored.id)
    .bind(&ctx.owner)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    if let Some(last) = last {
        let request = rows::request(&last)?;
        let same = last.get::<&str, _>("proposed_objective") == cmd.objective
            && last.get::<&str, _>("proposed_recommendation") == cmd.next_recommendation;
        if same {
            receipt.note = Some("unchanged".into());
            receipt.request = Some(rows::ref_of_request(&request));
            return Ok(receipt);
        }
        if request.state.is_unresolved() {
            return Err(ResourceError::Conflict("ledger_goal_decision_pending"));
        }
    }
    let objective_unchanged = state.objective.as_deref() == Some(&cmd.objective);
    if objective_unchanged
        && state.next_recommendation.as_deref() == Some(&cmd.next_recommendation)
    {
        receipt.note = Some("unchanged".into());
        return Ok(receipt);
    }
    let request = RequestOpen {
        request_key: format!("{REQUEST_PREFIX}{}", Uuid::new_v4()),
        task_id: None,
        request_kind: RequestKind::Choice,
        question: if objective_unchanged {
            format!("Approve a new direction for {}?", state.title)
        } else {
            format!("Change the objective for {}?", state.title)
        },
        context: Some(cmd.objective.clone()),
        options: vec![
            RequestOption {
                key: "approve".into(),
                label: "Approve".into(),
            },
            RequestOption {
                key: "decline".into(),
                label: "Decline".into(),
            },
        ],
        recommended: Some(cmd.next_recommendation.clone()),
        after_answer: "Approval records this direction in the ledger.".into(),
        blocking: false,
        action: None,
        expires_ms: None,
    };
    let card =
        super::super::request::open_with_delivery(c, ctx, &request, RequestDelivery::WebOnly)
            .await?
            .request
            .ok_or(ResourceError::Unavailable)?;
    sqlx::query("INSERT INTO ledger_goal_proposals(request_id,goal_id,objective,recommendation) VALUES(?,?,?,?)")
        .bind(card.id.to_string())
        .bind(&stored.id)
        .bind(&cmd.objective)
        .bind(&cmd.next_recommendation)
        .execute(&mut *c).await.map_err(unavailable)?;
    let failure = stored.failure()?;
    let revision = save(c, ctx, &stored, &state, failure.as_ref()).await?;
    append(
        c,
        ctx,
        &conversation,
        Some((cmd.goal_id, revision)),
        "goal.proposed",
        None,
    )
    .await?;
    receipt.applied = true;
    receipt.request = Some(card);
    Ok(receipt)
}

/// This choice changes durable scope. Only the interactive owner card can
/// record it; the agent's text-binding path cannot supply a choice.
pub(in crate::ledger) async fn verify_answer_route(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    request: &LedgerRequest,
) -> Result<bool> {
    let goal = is_goal_request(c, request).await?;
    if goal
        && !matches!(
            ctx.caller,
            Caller::Owner {
                channel: LedgerChannel::Web,
                source_message: None,
                ..
            }
        )
    {
        return Err(ResourceError::Conflict("ledger_goal_needs_owner_form"));
    }
    Ok(goal)
}

pub(in crate::ledger) async fn apply_answer(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    request: &LedgerRequest,
    declined: bool,
) -> Result<()> {
    let (id, objective, recommendation): (String, String, String) = sqlx::query_as(
        "SELECT goal_id,objective,recommendation FROM ledger_goal_proposals WHERE request_id=?",
    )
    .bind(request.id.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let id = LedgerGoalId(Uuid::parse_str(&id).map_err(unavailable)?);
    let conversation = request.conversation_id.to_string();
    let stored = goal(c, &ctx.owner, &conversation, id)
        .await?
        .ok_or(ResourceError::NotFound)?;
    let mut state = stored.state()?;
    let event = if declined {
        "goal.declined"
    } else {
        state.objective = Some(objective);
        state.next_recommendation = Some(recommendation);
        state.as_of_ms = Some(ctx.now);
        "goal.approved"
    };
    let failure = stored.failure()?;
    let revision = save(c, ctx, &stored, &state, failure.as_ref()).await?;
    append(c, ctx, &conversation, Some((id, revision)), event, None).await
}
