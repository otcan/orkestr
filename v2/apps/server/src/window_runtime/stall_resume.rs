//! Root release records have precedence over recovery of a manager stall.
use super::Controller;
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::{ConversationId, ExecutionWindowQueued, RunId};
use std::sync::Arc;

impl Controller {
    pub(crate) fn with_release_interruptions(
        mut self,
        records: Option<Arc<crate::release_interruption::ReleaseInterruptions>>,
    ) -> Self {
        self.release_interruptions = records;
        self
    }

    pub(in crate::window_runtime) async fn apply_release_stall_veto(
        &self,
        browser: &str,
        conversation: &ConversationId,
        run: &RunId,
    ) -> Result<bool, RuntimeStoreError> {
        let Some(grant) = self
            .release_interruptions
            .as_ref()
            .and_then(|records| records.grant(conversation, run, crate::deploy_drain::now_ms()))
        else {
            return Ok(false);
        };
        self.store
            .veto_released_stall_resume_authenticated(browser, conversation, &grant)
            .await
    }

    pub(super) async fn release_owns_stall_resume(
        &self,
        browser: &str,
        row: &ExecutionWindowQueued,
    ) -> Result<bool, RuntimeStoreError> {
        if self.release_interruptions.is_none()
            || !row.input_request_key.starts_with("stall-resume:")
        {
            return Ok(false);
        }
        let Some(source) = self
            .store
            .stall_resume_source_authenticated(browser, &row.conversation_id, &row.input_message_id)
            .await?
        else {
            return Ok(false);
        };
        self.apply_release_stall_veto(browser, &row.conversation_id, &source)
            .await
    }
}
