//! Durable response snapshots for agent timer mutations.
use super::*;

pub(super) struct MutationKey<'a> {
    pub operation: &'a str,
    pub target: Uuid,
    pub request: &'a str,
    pub digest: Option<&'a str>,
}

impl MutationKey<'_> {
    fn command_id(&self) -> String {
        crate::digest(&format!(
            "{}:{}:{}",
            self.operation, self.target, self.request
        ))
    }

    pub async fn replay(
        &self,
        tx: &mut SqliteConnection,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Step<Option<Mutation>> {
        let command_id = self.command_id();
        let prior: Option<(String, String)> = sqlx::query_as(
            "SELECT digest,receipt FROM ledger_command_receipts
             WHERE owner_id=? AND scope=? AND command_id=? AND kind='agent-timer.mutation'",
        )
        .bind(owner.to_string())
        .bind(format!("agent-timer:{conversation}"))
        .bind(&command_id)
        .fetch_optional(tx)
        .await
        .map_err(|_| "agent_timer_unavailable")?;
        let Some((digest, view)) = prior else {
            return Ok(None);
        };
        if digest != command_id && self.digest != Some(digest.as_str()) {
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
        let command_id = self.command_id();
        sqlx::query(
            "INSERT INTO ledger_command_receipts(owner_id,scope,command_id,kind,digest,receipt,created_ms)
             VALUES(?,?,?,'agent-timer.mutation',?,?,?)",
        )
        .bind(owner.to_string())
        .bind(format!("agent-timer:{conversation}"))
        .bind(&command_id)
        // Moves and controls replay by identity. Creates also bind the original body.
        .bind(digest.unwrap_or(&command_id))
        .bind(serde_json::to_string(view).map_err(unavailable)?)
        .bind(now_ms())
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
