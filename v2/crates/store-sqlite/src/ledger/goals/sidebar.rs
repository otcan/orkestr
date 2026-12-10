use super::*;
use orkestr_v2_contracts::{SidebarGoalPreview, SIDEBAR_MAX_ENTRIES};
use std::collections::BTreeMap;

impl Store {
    pub async fn sidebar_goal_previews(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversations: &[ConversationId],
    ) -> Result<BTreeMap<String, SidebarGoalPreview>> {
        if conversations.len() > SIDEBAR_MAX_ENTRIES {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let ids = serde_json::to_string(conversations).map_err(unavailable)?;
        let order = super::order::ORDER;
        let enrollment = super::super::task_center::goal_enrollment("d");
        let statement = super::super::task_center::visible(&format!(
            "SELECT d.conversation_id,{enrollment},
                 (SELECT count(*) FROM ledger_goals g
                  WHERE g.owner_id=d.owner_id AND g.conversation_id=d.conversation_id),
                 (SELECT json_extract(g.state,'$.title') FROM ledger_goals g
                  WHERE g.owner_id=d.owner_id AND g.conversation_id=d.conversation_id
                  ORDER BY {order} LIMIT 1)
             FROM conversation_directory d WHERE d.owner_id=?1
             AND d.conversation_id IN (SELECT conversation_id FROM visible)
             AND d.conversation_id IN (SELECT value FROM json_each(?2))"
        ));
        let rows: Vec<(String, bool, i64, Option<String>)> = sqlx::query_as(&statement)
            .bind(owner.to_string())
            .bind(ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .filter(|(_, enrolled, total, _)| *enrolled || *total > 0)
            .map(|(id, enrolled, total, title)| {
                (
                    id,
                    SidebarGoalPreview {
                        title,
                        total: total as usize,
                        enrolled,
                    },
                )
            })
            .collect())
    }
}
