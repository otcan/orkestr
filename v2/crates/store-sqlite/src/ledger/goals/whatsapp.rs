use super::*;
use orkestr_v2_contracts::ledger::whatsapp_goals::*;

const UNKNOWN_NUMBER: ResourceError = ResourceError::Conflict("ledger_goal_number_unknown");
const INVALID_ORDER: ResourceError = ResourceError::Conflict("ledger_goal_order_invalid");

/// Resolve references against the one order held under the adapter command's
/// write transaction, then use the owner goal writes for the actual changes.
pub(in crate::ledger) async fn apply(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    cmd: &WhatsappGoalCommand,
) -> Result<WhatsappGoalReceipt> {
    use WhatsappGoalCommandKind::*;
    let order = order::normalize(c, &ctx.owner, conversation).await?;
    if cmd.kind == Reorder {
        let selectors = cmd.order.as_ref().ok_or(ResourceError::Invalid)?;
        return reorder(c, ctx, conversation, &order, selectors).await;
    }
    let (receipt, n, title) = if cmd.kind == Add {
        let fields = GoalFields {
            title: cmd.title.clone().ok_or(ResourceError::Invalid)?,
            objective: cmd.done_when.clone().ok_or(ResourceError::Invalid)?,
            status: GoalStatus::Active,
            progress: None,
            next_step: None,
        };
        let n = order.len() as u32 + 1;
        let receipt = owner::create(c, ctx, conversation, order, &fields, None, false).await?;
        (receipt, n, fields.title)
    } else {
        let selector = if let Some(n) = cmd.goal_n {
            WhatsappGoalSelector::Number(n)
        } else {
            WhatsappGoalSelector::Id(cmd.goal_id.ok_or(ResourceError::Invalid)?)
        };
        let (id, index) = resolve(&order, selector)?;
        let stored = goal(c, &ctx.owner, conversation, id)
            .await?
            .ok_or(ResourceError::Unavailable)?;
        let mut state = stored.state()?;
        let n = match cmd.kind {
            Edit => {
                if let Some(title) = &cmd.title {
                    state.title.clone_from(title);
                }
                if let Some(done_when) = &cmd.done_when {
                    state.objective = Some(done_when.clone());
                }
                index as u32 + 1
            }
            Pause => {
                state.status = GoalStatus::Paused;
                index as u32 + 1
            }
            Done => {
                state.status = GoalStatus::Done;
                index as u32 + 1
            }
            MakeMain => order::arrange(c, ctx, conversation, order, id, Some(1)).await?,
            Add | Reorder => return Err(ResourceError::Invalid),
        };
        state.priority = Some(n);
        let title = state.title.clone();
        let receipt = owner::edit(c, ctx, conversation, &stored, state, false).await?;
        (receipt, n, title)
    };
    let GoalRef { id, revision } = receipt.goal.ok_or(ResourceError::Unavailable)?;
    Ok(WhatsappGoalReceipt {
        command_id: receipt.command_id,
        kind: receipt.kind,
        applied: receipt.applied,
        duplicate: false,
        n: Some(n),
        goal: Some(WhatsappGoalHit {
            n,
            id,
            title,
            revision,
        }),
        order: None,
    })
}

fn resolve(order: &[LedgerGoalId], target: WhatsappGoalSelector) -> Result<(LedgerGoalId, usize)> {
    match target {
        WhatsappGoalSelector::Number(n) => {
            let index = n.checked_sub(1).ok_or(UNKNOWN_NUMBER)? as usize;
            order
                .get(index)
                .copied()
                .map(|id| (id, index))
                .ok_or(UNKNOWN_NUMBER)
        }
        WhatsappGoalSelector::Id(id) => order
            .iter()
            .position(|candidate| *candidate == id)
            .map(|index| (id, index))
            .ok_or(ResourceError::NotFound),
    }
}

async fn reorder(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    original: &[LedgerGoalId],
    selectors: &[WhatsappGoalSelector],
) -> Result<WhatsappGoalReceipt> {
    let mut next = Vec::with_capacity(selectors.len());
    for &selector in selectors {
        let (id, _) = resolve(original, selector)?;
        if next.contains(&id) {
            return Err(INVALID_ORDER);
        }
        next.push(id);
    }
    if original.len() != next.len() {
        return Err(INVALID_ORDER);
    }
    order::persist(c, ctx, conversation, original, &next, None).await?;
    let mut hits = Vec::with_capacity(next.len());
    for (index, id) in next.iter().copied().enumerate() {
        let stored = goal(c, &ctx.owner, conversation, id)
            .await?
            .ok_or(ResourceError::Unavailable)?;
        hits.push(WhatsappGoalHit {
            n: index as u32 + 1,
            id,
            title: stored.state()?.title,
            revision: stored.revision,
        });
    }
    Ok(WhatsappGoalReceipt {
        command_id: ctx.command_id.to_owned(),
        kind: "goal.reordered".into(),
        applied: original != next,
        duplicate: false,
        n: None,
        goal: None,
        order: Some(hits),
    })
}
