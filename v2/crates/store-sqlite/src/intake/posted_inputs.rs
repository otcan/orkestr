use super::*;
use orkestr_v2_application::runtime::RuntimeStoreError;
use sqlx::SqliteConnection;

impl Store {
    /// Save an ordinary owner post together with its window intent. A browser
    /// replay reports the original intent and cannot give an older row one.
    pub async fn admit_owner_post(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        input: &MessageInput,
        reply_to: Option<&ReplyTo>,
        author: Option<InputAuthor>,
    ) -> Result<(Admission, bool)> {
        self.admit_with_request_source(
            owner,
            conversation,
            input,
            reply_to,
            None,
            None,
            author,
            Some(credential),
            None,
            matches!(author, None | Some(InputAuthor::Owner)),
        )
        .await
    }
}

pub(super) async fn ensure_intent(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    input: &MessageInput,
    admission: &Admission,
    browser: bool,
) -> Result<bool> {
    let receipt = &admission.receipt;
    let key = format!("owner-post:{}", receipt.event_id.0);
    if admission.duplicate {
        return sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM execution_window_queue WHERE event_id=? AND semantic_digest GLOB ?)")
            .bind(receipt.event_id.to_string()).bind(crate::production_runtime::OWNER_POST_PATTERN).fetch_one(tx).await.map_err(db);
    }
    if !browser {
        return Ok(false);
    }
    let restricted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM restricted_threads WHERE conversation_id=? AND enabled=1)",
    )
    .bind(conversation.to_string())
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if restricted {
        return Ok(false);
    }
    crate::production_runtime::enqueue_trusted_intent(
        tx,
        owner,
        conversation,
        receipt.message_id.clone(),
        receipt.event_id.clone(),
        &input.client_message_id,
        key,
    )
    .await
    .map_err(|error| match error {
        RuntimeStoreError::Busy => StoreError::WindowQueueFull,
        RuntimeStoreError::InvalidInput => StoreError::Invalid,
        RuntimeStoreError::Conflict | RuntimeStoreError::Fenced => StoreError::Conflict,
        _ => StoreError::Unavailable,
    })?;
    Ok(true)
}
