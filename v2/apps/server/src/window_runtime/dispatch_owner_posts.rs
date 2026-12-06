use super::*;

impl Controller {
    /// Reconcile only an exact committed close. The broker still applies its
    /// own custody checks, including after a server restart.
    pub(super) async fn prepare_owner_successor(
        &self,
        browser: &str,
        closed: &ExecutionWindowStatus,
    ) -> bool {
        let conversation = &closed.conversation_id;
        let rebuild = match self.existing(conversation) {
            Some(entry) => match entry.owner_successor_local_ready().await {
                Some(rebuild) => rebuild,
                None => return false,
            },
            None => false,
        };
        let ready = self.prepare_owner_broker_predecessor(browser, closed).await;
        ready && (!rebuild || self.forget(conversation).is_ok())
    }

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
