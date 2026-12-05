//! Session-bound browser and trusted internal boundaries for guarded Stop.
use super::stop_origin::StopMode;
use super::*;
use orkestr_v2_contracts::{
    ConversationId, ExecutionControlRequest, ExecutionStopOutcome, ExecutionStopReceipt,
};
impl Store {
    /// Trusted internal boundary; cached owner is not current browser authority.
    /// HTTP callers must use stop_execution_authenticated instead. This still
    /// requires a production supervisor-bound handle; an ordinary unbound Store
    /// cannot mint cancellation authority from a browser's IDs or request text.
    /// Same key + same expected revision replays the original receipt even after
    /// status advances; changed revision conflicts and never sends more control.
    pub async fn stop_execution(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
    ) -> Result<ExecutionStopReceipt> {
        self.stop_execution_guarded(owner, conversation, input, None)
            .await
    }

    /// Browser boundary: revalidate the exact original credential inside the
    /// cancellation write transaction, before both fresh and replay lookups.
    /// HTTP composition must independently enforce Origin and CSRF.
    pub async fn stop_execution_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
    ) -> Result<ExecutionStopReceipt> {
        Ok(self
            .stop_execution_control_authenticated(credential, conversation, input)
            .await?
            .0)
    }

    /// Trusted server-only control handoff. The second value is the exact durable
    /// cancellation receipt from the SAME authenticated transaction, never a
    /// reconstruction from status. Keep it server-side; serialize only the first.
    /// It authorizes cancellation acknowledgement, never execution or renewal.
    pub async fn stop_execution_control_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
    ) -> Result<(ExecutionStopReceipt, CancelReceipt)> {
        self.stop_execution_control_authenticated_holding(credential, conversation, input, true)
            .await
    }

    /// `stop_execution_control_authenticated`, where the server decides
    /// whether to cut a queue boundary during native attach.
    pub async fn stop_execution_control_authenticated_holding(
        &self,
        credential: &str,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
        hold_inputs: bool,
    ) -> Result<(ExecutionStopReceipt, CancelReceipt)> {
        let mode = if hold_inputs {
            StopMode::Hold
        } else {
            StopMode::PreserveQueue
        };
        self.stop_execution_with_mode(credential, conversation, input, mode)
            .await
    }

    /// Release train Stop requires a current interactive owner browser session.
    pub async fn stop_execution_for_release_train_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
    ) -> Result<(ExecutionStopReceipt, CancelReceipt)> {
        self.stop_execution_with_mode(credential, conversation, input, StopMode::ReleaseTrain)
            .await
    }

    async fn stop_execution_with_mode(
        &self,
        credential: &str,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
        mode: StopMode,
    ) -> Result<(ExecutionStopReceipt, CancelReceipt)> {
        if credential.is_empty() || credential.len() > 1024 {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let owner = self
            .authenticate(credential)
            .await
            .map_err(|_| RuntimeStoreError::Unavailable)?
            .ok_or(RuntimeStoreError::Unauthorized)?;
        #[cfg(feature = "fixture-test-controls")]
        self.production_checkpoint("stop-after-authentication")
            .await?;
        self.stop_execution_control_guarded(&owner, conversation, input, Some(credential), mode)
            .await
    }

    pub(super) async fn stop_execution_guarded(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
        credential: Option<&str>,
    ) -> Result<ExecutionStopReceipt> {
        Ok(self
            .stop_execution_control_guarded(owner, conversation, input, credential, StopMode::Hold)
            .await?
            .0)
    }

    async fn stop_execution_control_guarded(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
        credential: Option<&str>,
        mode: StopMode,
    ) -> Result<(ExecutionStopReceipt, CancelReceipt)> {
        if !input.is_valid() || !valid(&input.request_key) || conversation.0.is_nil() {
            return Err(RuntimeStoreError::InvalidInput);
        }
        let (receipt, revision) = self
            .production_cancel_guarded(
                owner,
                &input.run_id,
                &input.request_key,
                Some((
                    conversation,
                    input.expected_revision,
                    input.expected_control_revision,
                )),
                credential,
                mode,
            )
            .await?;
        let outcome = match (receipt.state, receipt.inflight_status) {
            (RunState::Cancelled, InflightStatus::NotDispatched) => {
                ExecutionStopOutcome::NotDispatched
            }
            (RunState::CancelRequested, InflightStatus::Unknown) => {
                ExecutionStopOutcome::RequestedUnknown
            }
            _ => return Err(RuntimeStoreError::Unavailable),
        };
        Ok((
            ExecutionStopReceipt {
                schema_version: 1,
                conversation_id: conversation.clone(),
                run_id: input.run_id.clone(),
                request_key: input.request_key.clone(),
                requested_revision: input.expected_revision,
                revision,
                outcome,
            },
            receipt,
        ))
    }
}
