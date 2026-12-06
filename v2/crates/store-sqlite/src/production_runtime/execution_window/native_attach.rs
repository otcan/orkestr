use super::*;
use orkestr_v2_contracts::ConversationProvider;

impl Store {
    /// Sample window and primary Deep identity in one authenticated snapshot.
    /// The server holds its opening lock across this read and continuity writes.
    pub async fn native_attach_idle_authenticated(
        &self,
        browser: &str,
        conversation: &ConversationId,
        held: Option<(Uuid, Uuid, ConversationProvider)>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, browser).await?;
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        let idle: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM execution_windows WHERE owner_id=? AND conversation_id=? AND state!='closed')",
        )
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let idle = match held {
            Some((session, native, provider)) if idle => {
                let current: Option<(String, Option<String>, String)> = sqlx::query_as(
                    "SELECT id,native_session_id,provider_kind FROM session_bindings
                     WHERE owner_id=? AND conversation_id=? AND role='deep'
                       AND deep_slot=0 AND state!='retired' ORDER BY rowid DESC LIMIT 1",
                )
                .bind(owner.to_string())
                .bind(conversation.to_string())
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
                current.is_some_and(|(current_session, current_native, current_provider)| {
                    Uuid::parse_str(&current_session).ok() == Some(session)
                        && current_native
                            .as_deref()
                            .and_then(|id| Uuid::parse_str(id).ok())
                            == Some(native)
                        && current_provider == provider.as_str()
                })
            }
            _ => idle,
        };
        tx.commit().await.map_err(db)?;
        Ok(idle)
    }
}
