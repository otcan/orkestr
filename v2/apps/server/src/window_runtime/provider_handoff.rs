//! Provider changes use the same admission lock and custody proof as reset.
use super::*;
use orkestr_v2_contracts::{ConversationProvider, ProviderHandoffReceipt, ProviderHandoffRequest};

pub(crate) enum HandoffError {
    AttachHeld,
    OperatorPolicy,
    Refused,
    Uncertain,
}
fn store_failure(error: RuntimeStoreError) -> HandoffError {
    if matches!(error, RuntimeStoreError::Unavailable) {
        HandoffError::Uncertain
    } else {
        HandoffError::Refused
    }
}

impl Controller {
    pub(crate) async fn handoff_provider(
        &self,
        browser: &str,
        conversation: &ConversationId,
        request: &ProviderHandoffRequest,
    ) -> Result<ProviderHandoffReceipt, HandoffError> {
        // Returning an existing decision is read-only, even if a later window
        // is now active. Authenticate and compare semantics inside the Store.
        if let Some(receipt) = self
            .store
            .provider_handoff_existing_authenticated(browser, conversation, request)
            .await
            .map_err(store_failure)?
        {
            return Ok(receipt);
        }
        let _opening = self.opening.lock().await;
        if let Some(receipt) = self
            .store
            .provider_handoff_existing_authenticated(browser, conversation, request)
            .await
            .map_err(store_failure)?
        {
            return Ok(receipt);
        }
        if self.native_attach_held(conversation) {
            return Err(HandoffError::AttachHeld);
        }
        if self.live_owner(conversation).await {
            return Err(HandoffError::Refused);
        }
        let window = self
            .store
            .execution_window_status_authenticated(browser, conversation)
            .await
            .map_err(store_failure)?
            .ok_or(HandoffError::Refused)?;
        if window.window_id != request.window_id
            || window.generation != request.generation
            || window.state != ExecutionWindowState::Closed
            || !self.manager_released(&window, true).await
        {
            return Err(HandoffError::Refused);
        }
        // This guard uses the policy active at decision time. If an operator enables a
        // matching native handoff rule with a configured target and restarts after an
        // owner same-provider refresh but before its first successor input, the window's
        // only handoff row fences that switch (0073, UNIQUE(window_id)). The FIFO head
        // blocks until an operator makes another routing decision or retires the input
        // through the owner API after queue withdrawal. The owner API refuses retirement
        // while the queue row is active.
        // A follow-up migration must replace window-only uniqueness, preserve immutable
        // receipts and exact-key replay, and select successor context by provider generation.
        let allow_same_provider = match &self.config.provider_routing {
            Some(policy) if policy.allow_native_handoff => {
                let inherited = self
                    .store
                    .conversation_provider_policy_rules(&self.config.owner_id, conversation)
                    .await
                    .map_err(store_failure)?;
                !policy.can_exclude(
                    conversation,
                    request.target_provider,
                    &inherited,
                    |target| target != ConversationProvider::Claude || self.config.claude.is_some(),
                )
            }
            _ => true,
        };
        if self.native_attach_held(conversation) {
            return Err(HandoffError::AttachHeld);
        }
        let receipt = self
            .store
            .handoff_provider_with_owner_policy(browser, conversation, request, allow_same_provider)
            .await
            .map_err(|error| {
                if !allow_same_provider && error == RuntimeStoreError::InvalidInput {
                    HandoffError::OperatorPolicy
                } else {
                    store_failure(error)
                }
            })?;
        self.forget(conversation)
            .map_err(|_| HandoffError::Uncertain)?;
        Ok(receipt)
    }
}
