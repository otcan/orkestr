//! Queue reads shared by single routes and the owner status snapshot.
use super::*;
use orkestr_v2_contracts::{ExecutionWindowQueued, MAX_QUEUED_WINDOW_REQUESTS};

impl Store {
    pub(super) async fn queue_entries_snapshot(
        &self,
        tx: &mut SqliteConnection,
        owner: &OwnerId,
        conversation: Option<&ConversationId>,
    ) -> Result<Vec<ExecutionWindowQueued>> {
        let mut result = Vec::new();
        for row in self
            .queue_rows_snapshot(tx, owner, conversation, false)
            .await?
        {
            result.push(super::queue::queued(tx, &row).await?);
        }
        Ok(result)
    }

    pub(super) async fn queue_rows_snapshot(
        &self,
        tx: &mut SqliteConnection,
        owner: &OwnerId,
        conversation: Option<&ConversationId>,
        automatic_only: bool,
    ) -> Result<Vec<SqliteRow>> {
        #[cfg(test)]
        if conversation.is_none() {
            self.status_read_counts()
                .global_queue
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        sqlx::query("SELECT * FROM execution_window_queue WHERE owner_id=? AND state='queued' AND (? IS NULL OR conversation_id=?) AND (? IS NULL OR semantic_digest GLOB ?) ORDER BY position LIMIT ?")
            .bind(owner.to_string())
            .bind(conversation.map(|c| c.to_string())).bind(conversation.map(|c| c.to_string()))
            .bind(automatic_only.then_some(super::queue::OWNER_POST_PATTERN))
            .bind(super::queue::OWNER_POST_PATTERN)
            .bind(i64::from(MAX_QUEUED_WINDOW_REQUESTS))
            .fetch_all(tx).await.map_err(db)
    }

    pub(super) async fn live_windows_snapshot(
        &self,
        tx: &mut SqliteConnection,
        owner: &OwnerId,
    ) -> Result<u32> {
        #[cfg(test)]
        self.status_read_counts()
            .global_live
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let clock = now(&mut *tx).await?;
        let count: i64 = sqlx::query_scalar(LIVE_WINDOWS)
            .bind(owner.to_string())
            .bind(clock)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        u32::try_from(count).map_err(db)
    }
}
