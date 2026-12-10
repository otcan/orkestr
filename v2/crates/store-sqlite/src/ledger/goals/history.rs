use super::*;
use orkestr_v2_contracts::task_center::{GoalHistoryEntry, GoalHistoryPage};

const LIMIT: usize = 50;

impl Store {
    pub async fn task_center_goal_history(
        &self,
        credential: &str,
        owner: &OwnerId,
        goal: LedgerGoalId,
        before: Option<i64>,
    ) -> Result<GoalHistoryPage> {
        if goal.0.is_nil() || before.is_some_and(|n| n <= 0) {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let owner = owner.to_string();
        let id = goal.to_string();
        let visible = super::super::task_center::visible(
            "SELECT EXISTS(SELECT 1 FROM ledger_goals g JOIN visible v USING(conversation_id)
               WHERE g.owner_id=?1 AND g.id=?2)",
        );
        let exists: bool = sqlx::query_scalar(&visible)
            .bind(&owner)
            .bind(&id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        if !exists {
            return Err(ResourceError::NotFound);
        }
        let rows: Vec<(i64, i64, String, String, i64, Option<String>)> = sqlx::query_as(
            "SELECT sequence,goal_revision,event,actor,occurred_ms,channel FROM ledger_goal_events
             WHERE owner_id=?1 AND goal_id=?2 AND (?3 IS NULL OR sequence<?3)
             ORDER BY sequence DESC LIMIT ?4",
        )
        .bind(owner)
        .bind(id)
        .bind(before)
        .bind(LIMIT as i64 + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let more = rows.len() > LIMIT;
        let events: Vec<GoalHistoryEntry> = rows
            .into_iter()
            .take(LIMIT)
            .map(|(sequence, revision, event, actor, occurred_ms, channel)| {
                let actor = LedgerActor::parse(&actor).ok_or(ResourceError::Unavailable)?;
                Ok(GoalHistoryEntry {
                    sequence,
                    revision,
                    event,
                    actor,
                    channel: channel.as_deref().and_then(LedgerChannel::parse),
                    occurred_ms,
                })
            })
            .collect::<Result<_>>()?;
        let next_before = more
            .then(|| events.last().map(|event| event.sequence))
            .flatten();
        tx.commit().await.map_err(unavailable)?;
        Ok(GoalHistoryPage {
            events,
            next_before,
        })
    }
}
