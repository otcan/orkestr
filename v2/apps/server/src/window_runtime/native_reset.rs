use super::*;
use orkestr_v2_contracts::{ClaudeNativeResetReceipt, ClaudeNativeResetRequest};

pub(crate) enum NativeResetError {
    AttachHeld,
    Refused,
}

impl Controller {
    /// A new reset requires an idle controller and release of the exact window.
    pub(crate) async fn reset_claude_native(
        &self,
        browser: &str,
        conversation: &ConversationId,
        request: &ClaudeNativeResetRequest,
    ) -> Result<ClaudeNativeResetReceipt, NativeResetError> {
        let replay = || {
            self.store
                .claude_native_reset_existing_authenticated(browser, conversation, request)
        };
        if let Some(receipt) = replay().await.map_err(|_| NativeResetError::Refused)? {
            return Ok(receipt);
        }
        let _opening = self.opening.lock().await;
        if let Some(receipt) = replay().await.map_err(|_| NativeResetError::Refused)? {
            return Ok(receipt);
        }
        if self.native_attach_held(conversation) {
            return Err(NativeResetError::AttachHeld);
        }
        if self.live_owner(conversation).await {
            return Err(NativeResetError::Refused);
        }
        let window = self
            .store
            .execution_window_status_authenticated(browser, conversation)
            .await
            .map_err(|_| NativeResetError::Refused)?
            .ok_or(NativeResetError::Refused)?;
        if window.window_id != request.window_id
            || window.generation != request.generation
            || window.state != ExecutionWindowState::Closed
            || !self.manager_released(&window, true).await
        {
            return Err(NativeResetError::Refused);
        }
        if self.native_attach_held(conversation) {
            return Err(NativeResetError::AttachHeld);
        }
        let receipt = self
            .store
            .reset_claude_native_authenticated(browser, conversation, request)
            .await
            .map_err(|_| NativeResetError::Refused)?;
        self.forget(conversation)
            .map_err(|_| NativeResetError::Refused)?;
        Ok(receipt)
    }
}
