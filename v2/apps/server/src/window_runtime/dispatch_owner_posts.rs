use super::*;

impl Controller {
    /// Browser posts open a fresh window. The broker has no retry for an
    /// acknowledged, unrun browser join released at close.
    pub(super) async fn retire_before_owner_post(
        &self,
        browser: &str,
        row: &ExecutionWindowQueued,
    ) -> Result<bool, RuntimeStoreError> {
        if self.withdraw_unavailable_owner_post(browser, row).await? {
            return Ok(true);
        }
        let Some(entry) = self.existing(&row.conversation_id) else {
            return Ok(false);
        };
        Ok(entry.retire_if_idle(browser).await.unwrap_or(false))
    }

    pub(super) async fn withdraw_unavailable_owner_post(
        &self,
        browser: &str,
        row: &ExecutionWindowQueued,
    ) -> Result<bool, RuntimeStoreError> {
        match self
            .store
            .check_execution_window_source_authenticated(
                browser,
                &row.conversation_id,
                &opening_request(row),
            )
            .await
        {
            Ok(()) => Ok(false),
            Err(RuntimeStoreError::Fenced) => {
                self.withdraw(browser, row, QueuedWindowWithdrawal::InputUnavailable)
                    .await?;
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }
}
