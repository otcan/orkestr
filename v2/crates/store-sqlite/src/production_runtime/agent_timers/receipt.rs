//! Durable response snapshots for agent timer mutations.
use super::*;

pub(super) struct MutationKey<'a> {
    pub operation: &'a str,
    pub target: Uuid,
    pub request: &'a str,
    pub digest: Option<&'a str>,
}

impl MutationKey<'_> {
    pub async fn replay(
        &self,
        tx: &mut SqliteConnection,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Step<Option<Mutation>> {
        let prior: Option<(Option<String>, String)> = sqlx::query_as(
            "SELECT request_digest,timer_view FROM agent_timer_receipts
             WHERE owner_id=? AND conversation_id=? AND operation=? AND target_namespace=? AND request_key=?",
        )
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(self.operation)
        .bind(self.target.to_string())
        .bind(self.request)
        .fetch_optional(tx)
        .await
        .map_err(|_| "agent_timer_unavailable")?;
        let Some((digest, view)) = prior else {
            return Ok(None);
        };
        if digest.is_some() && digest.as_deref() != self.digest {
            return Err("agent_timer_conflict");
        }
        let view = serde_json::from_str(&view).map_err(|_| "agent_timer_unavailable")?;
        Ok(Some(Mutation::Replay(view)))
    }

    pub async fn record(
        &self,
        tx: &mut SqliteConnection,
        owner: &OwnerId,
        conversation: &ConversationId,
        view: &AgentTimerView,
        digest: Option<&str>,
    ) -> R<()> {
        sqlx::query(
            "INSERT INTO agent_timer_receipts(owner_id,conversation_id,operation,target_namespace,request_key,request_digest,timer_view)
             VALUES(?,?,?,?,?,?,?)",
        )
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(self.operation)
        .bind(self.target.to_string())
        .bind(self.request)
        .bind(digest)
        .bind(serde_json::to_string(view).map_err(unavailable)?)
        .execute(tx)
        .await
        .map_err(unavailable)?;
        Ok(())
    }
}

pub(super) enum Mutation {
    Fresh {
        namespace: Uuid,
        changed: bool,
        outcome: &'static str,
    },
    Replay(AgentTimerView),
    /// Operations accepted before response snapshots were introduced.
    LegacyReplay(Uuid),
}

impl Mutation {
    pub fn fresh(namespace: Uuid, changed: bool, outcome: &'static str) -> Self {
        Self::Fresh {
            namespace,
            changed,
            outcome,
        }
    }
}
