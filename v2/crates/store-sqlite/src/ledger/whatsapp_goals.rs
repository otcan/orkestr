use super::{
    command::Ctx,
    source::{check_adapter_input, NOT_OWNER},
    *,
};
use orkestr_v2_contracts::ledger::whatsapp_goals::*;

impl Store {
    async fn whatsapp_goals_scope(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        write: bool,
    ) -> Result<Transaction<'_, Sqlite>> {
        let mut tx = self
            .ledger_session_scope(credential, owner, write, false)
            .await?;
        let adapter: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM auth_sessions s JOIN service_credentials k
               ON k.id=s.service_credential_id AND k.owner_id=s.owner_id
             WHERE s.token_hash=? AND s.owner_id=? AND s.kind='service_browser'
               AND k.purpose IS NULL AND k.revoked=0 AND k.expires_at>unixepoch())",
        )
        .bind(crate::digest(credential))
        .bind(owner.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if !adapter {
            return Err(ResourceError::Unauthorized);
        }
        crate::conversation_resources::owned(&mut tx, owner, conversation).await?;
        if !enrolled(&mut tx, &owner.to_string(), &conversation.to_string()).await? {
            return Err(ResourceError::Conflict("ledger_not_enrolled"));
        }
        Ok(tx)
    }

    pub async fn ledger_whatsapp_goals(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<WhatsappGoals> {
        let mut tx = self
            .whatsapp_goals_scope(credential, owner, conversation, false)
            .await?;
        let owner = owner.to_string();
        let conversation = conversation.to_string();
        let now = now_ms();
        let page = goals::list(&mut tx, &owner, &conversation, now).await?;
        let goals: Vec<_> = page
            .goals
            .into_iter()
            .enumerate()
            .map(|(index, goal)| project_goal(index as u32 + 1, goal))
            .collect();
        // Goal directions are ledger request cards too. Count each open card
        // once, including cards whose answers must be given in the web UI.
        let numbers: Vec<i64> = sqlx::query_scalar(
            "SELECT number FROM ledger_requests WHERE owner_id=? AND conversation_id=?
             AND state='open' AND (expires_ms IS NULL OR expires_ms>?) ORDER BY number",
        )
        .bind(&owner)
        .bind(&conversation)
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let footer = WhatsappGoalsFooter {
            main_goal: goals.first().map(|goal| WhatsappMainGoal {
                n: goal.n,
                title: goal.title.clone(),
                progress_text: goal.progress.clone(),
            }),
            extra_goals: goals.len().saturating_sub(1),
            open_decisions: numbers.len(),
            decision_refs: numbers.into_iter().map(request_ref).collect(),
            open_tasks: open_tasks(&mut tx, &owner, &conversation),
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(WhatsappGoals {
            goals,
            footer,
            goals_enabled: page.goals_enabled,
        })
    }

    pub async fn ledger_whatsapp_goal_command(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        envelope: &WhatsappGoalCommandEnvelope,
    ) -> Result<WhatsappGoalReceipt> {
        if !envelope.is_valid() {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self
            .whatsapp_goals_scope(credential, owner, conversation, true)
            .await?;
        let caller = Caller::Owner {
            owner: owner.clone(),
            channel: LedgerChannel::Whatsapp,
            source_message: Some(envelope.source_message_id),
            binding: None,
        };
        let ctx = Ctx {
            caller: &caller,
            command_id: &envelope.command_id,
            owner: owner.to_string(),
            now: now_ms(),
        };
        let conversation = conversation.to_string();
        let message = envelope.source_message_id;
        let found = owner_message(&mut tx, &ctx.owner, &conversation, message).await?;
        check_adapter_input(&found)?;
        if found.accepted_ms.is_none() {
            return Err(NOT_OWNER);
        }

        let source = message.to_string();
        let digest = crate::digest(
            &serde_json::to_string(&(&conversation, &source, &envelope.command))
                .map_err(unavailable)?,
        );
        let receipt = if let Some(replay) = replay_goal(&mut tx, &ctx, &source, &digest).await? {
            replay
        } else {
            // Like the request binder, refuse inputs superseded before apply.
            // Revision notices themselves are outside the goals command API.
            if !binding_input(&mut tx, &ctx.owner, &conversation, message, found)
                .await?
                .is_some_and(|input| input.edit_notice.is_none())
            {
                return Err(NOT_OWNER);
            }
            let receipt =
                goals::apply_whatsapp(&mut tx, &ctx, &conversation, &envelope.command).await?;
            sqlx::query(
                "INSERT INTO ledger_whatsapp_goal_receipts
                   (owner_id,conversation_id,source_message_id,command_id,digest,receipt)
                 VALUES(?,?,?,?,?,?)",
            )
            .bind(&ctx.owner)
            .bind(&conversation)
            .bind(&source)
            .bind(ctx.command_id)
            .bind(&digest)
            .bind(serde_json::to_string(&receipt).map_err(unavailable)?)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            receipt
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(receipt)
    }
}

async fn replay_goal(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    source: &str,
    digest: &str,
) -> Result<Option<WhatsappGoalReceipt>> {
    // When the two keys point to different prior commands, the command ID
    // collision takes precedence. In all cases the original receipt is frozen.
    let row: Option<(bool, String, String)> = sqlx::query_as(
        "SELECT command_id=?2 AS same_key,digest,receipt FROM ledger_whatsapp_goal_receipts
         WHERE owner_id=?1 AND (command_id=?2 OR source_message_id=?3)
         ORDER BY same_key DESC LIMIT 1",
    )
    .bind(&ctx.owner)
    .bind(ctx.command_id)
    .bind(source)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    let Some((same_key, stored, receipt)) = row else {
        return Ok(None);
    };
    if stored != digest {
        return Err(ResourceError::Conflict(if same_key {
            "ledger_command_conflict"
        } else {
            "ledger_source_conflict"
        }));
    }
    let mut receipt: WhatsappGoalReceipt = serde_json::from_str(&receipt).map_err(unavailable)?;
    receipt.duplicate = true;
    Ok(Some(receipt))
}

fn project_goal(n: u32, goal: LedgerGoal) -> WhatsappGoal {
    let decision_ref = goal
        .pending_decision
        .filter(|request| request.state == RequestState::Open)
        .map(|request| request.short_ref);
    WhatsappGoal {
        n,
        id: goal.id,
        title: goal.state.title,
        done_when: goal.state.objective,
        status: match goal.state.status {
            GoalStatus::Active | GoalStatus::Unknown => WhatsappGoalStatus::Active,
            GoalStatus::Paused | GoalStatus::Failed => WhatsappGoalStatus::Paused,
            GoalStatus::Done => WhatsappGoalStatus::Done,
        },
        progress: goal.state.progress,
        next_step: goal.state.next_recommendation,
        decision_needed: decision_ref.is_some(),
        decision_ref,
        owner_set: goal.state.owner_authored,
        updated_ms: goal.updated_ms,
    }
}

fn open_tasks(_c: &mut Conn, _owner: &str, _conversation: &str) -> u64 {
    // TODO(Task Center Tasks): use the Tasks lane's scoped open-task count.
    0
}
