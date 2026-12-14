use super::*;

const PRIORITY: &str = "coalesce(json_extract(g.state,'$.priority'),2147483647)";
pub(in crate::ledger) const ORDER: &str =
    "coalesce(json_extract(g.state,'$.priority'),2147483647),g.id";

/// The same dense position as the per-thread projection, even for old rows.
pub(super) fn read_position() -> String {
    let peer = PRIORITY.replace("g.state", "peer.state");
    format!(
        "1 + (SELECT count(*) FROM ledger_goals peer
           WHERE peer.owner_id=g.owner_id AND peer.conversation_id=g.conversation_id
             AND ({peer}, peer.id) < ({PRIORITY}, g.id))"
    )
}

/// Materialize positions for older goals before editing. Both read models already
/// project exactly these positions, so normalization does not change a read.
pub(super) async fn normalize(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
) -> Result<Vec<LedgerGoalId>> {
    let rows: Vec<(String, Option<u32>)> = sqlx::query_as(&format!(
        "SELECT g.id,json_extract(g.state,'$.priority') FROM ledger_goals g
         WHERE g.owner_id=? AND g.conversation_id=? ORDER BY {ORDER} LIMIT ?"
    ))
    .bind(owner)
    .bind(conversation)
    .bind(GOALS_PER_CONVERSATION as i64 + 1)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    if rows.len() > GOALS_PER_CONVERSATION {
        return Err(ResourceError::Unavailable);
    }
    let mut ids = Vec::with_capacity(rows.len());
    for (index, (id, priority)) in rows.into_iter().enumerate() {
        let position = (index + 1) as u32;
        if priority != Some(position) {
            sqlx::query("UPDATE ledger_goals SET state=json_set(state,'$.priority',?) WHERE id=?")
                .bind(position)
                .bind(&id)
                .execute(&mut *c)
                .await
                .map_err(unavailable)?;
        }
        ids.push(LedgerGoalId(Uuid::parse_str(&id).map_err(unavailable)?));
    }
    Ok(ids)
}

pub(super) async fn arrange(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    order: Vec<LedgerGoalId>,
    target: LedgerGoalId,
    position: Option<u32>,
) -> Result<u32> {
    let original = order.clone();
    let mut order = order;
    let current = order
        .iter()
        .position(|id| *id == target)
        .unwrap_or(order.len());
    if current < order.len() {
        order.remove(current);
    }
    let pending = position
        .map_or(current, |n| n as usize - 1)
        .min(order.len());
    order.insert(pending, target);
    persist(c, ctx, conversation, &original, &order, Some(target)).await?;
    Ok(pending as u32 + 1)
}

pub(super) async fn persist(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    original: &[LedgerGoalId],
    order: &[LedgerGoalId],
    target: Option<LedgerGoalId>,
) -> Result<()> {
    for (index, id) in order.iter().copied().enumerate() {
        if Some(id) == target || original.get(index) == Some(&id) {
            continue;
        }
        let peer = goal(c, &ctx.owner, conversation, id)
            .await?
            .ok_or(ResourceError::Unavailable)?;
        let mut state = peer.state()?;
        state.priority = Some(index as u32 + 1);
        let revision = save(c, ctx, &peer, &state, peer.failure()?.as_ref()).await?;
        append(
            c,
            ctx,
            conversation,
            Some((id, revision)),
            "goal.reordered",
            None,
        )
        .await?;
    }
    Ok(())
}

/// Claims internal delivery markers as part of the next eligible Deep dispatch.
/// The originating goal.set event already records the owner's request.
pub(crate) async fn take_notice(c: &mut Conn, owner: &str, conversation: &str) -> Result<bool> {
    let changed = sqlx::query(
        "UPDATE ledger_goals SET state=json_remove(state,'$.notify_revision')
         WHERE owner_id=? AND conversation_id=? AND json_extract(state,'$.notify_revision') IS NOT NULL"
    )
    .bind(owner)
    .bind(conversation)
    .execute(c)
    .await
    .map_err(unavailable)?
    .rows_affected();
    Ok(changed != 0)
}
