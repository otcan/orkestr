//! Read the bounded owner directory and its Core live-map fields in one snapshot.
use super::*;
use orkestr_v2_contracts::{ConversationSummary, ExecutionStatus, LIVE_MAP_MAX_CONVERSATIONS};
use std::collections::HashMap;

pub struct LiveMapConversationSnapshot {
    pub summary: ConversationSummary,
    pub window: Result<Option<ExecutionWindowStatus>>,
    pub execution: Result<Option<ExecutionStatus>>,
}

impl Store {
    pub async fn live_map_conversations_authenticated(
        &self,
        credential: &str,
        expected_owner: &OwnerId,
    ) -> Result<(Vec<LiveMapConversationSnapshot>, bool)> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        if &owner != expected_owner {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let owner_key = owner.to_string();
        let page = crate::conversations::page_in(
            &mut tx,
            &owner_key,
            0,
            LIVE_MAP_MAX_CONVERSATIONS as u32,
        )
        .await?;
        let mut windows = latest_windows(&mut tx, &owner_key, &page.conversations).await;
        let mut rows = Vec::with_capacity(page.conversations.len());
        for summary in page.conversations {
            let window = match &mut windows {
                Ok(windows) => windows
                    .remove(&summary.conversation_id.to_string())
                    .transpose(),
                Err(error) => Err(*error),
            };
            let execution = self
                .execution_status_snapshot(
                    &mut tx,
                    &owner,
                    &summary.conversation_id,
                    None,
                    None,
                    false,
                )
                .await;
            rows.push(LiveMapConversationSnapshot {
                summary,
                window,
                execution,
            });
        }
        tx.commit().await.map_err(db)?;
        Ok((rows, page.next_cursor.is_some()))
    }
}

// One index seek per listed conversation, including its latest closed window.
// The bound page keeps this read independent of the total owner history.
async fn latest_windows(
    tx: &mut SqliteConnection,
    owner: &str,
    conversations: &[ConversationSummary],
) -> Result<HashMap<String, Result<ExecutionWindowStatus>>> {
    if conversations.is_empty() {
        return Ok(HashMap::new());
    }
    let mut query = sqlx::QueryBuilder::new("WITH listed(id) AS (");
    query.push_values(conversations, |mut bind, row| {
        bind.push_bind(row.conversation_id.to_string());
    });
    query.push(
        ") SELECT w.* FROM listed JOIN execution_windows w ON w.id=(
        SELECT l.id FROM execution_windows l WHERE l.owner_id=",
    );
    query.push_bind(owner);
    query.push(" AND l.conversation_id=listed.id ORDER BY l.generation DESC LIMIT 1)");
    let rows = query.build().fetch_all(tx).await.map_err(db)?;
    Ok(rows
        .iter()
        .map(|row| (row.get("conversation_id"), status(row)))
        .collect())
}
