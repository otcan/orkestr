use super::*;

pub(crate) async fn enabled(c: &mut Conn, owner: &str, conversation: &str) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_goal_settings g JOIN ledger_enrollments e
           USING(owner_id,conversation_id) WHERE g.owner_id=? AND g.conversation_id=?)",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

pub(in crate::ledger) async fn list(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
) -> Result<GoalPage> {
    let goals_enabled = enabled(c, owner, conversation).await?;
    let rows: Vec<StoredGoal> = sqlx::query_as(
        "SELECT id,state,source_failure,revision,last_actor,last_agent_run_id FROM ledger_goals
         WHERE owner_id=? AND conversation_id=? ORDER BY id LIMIT ?",
    )
    .bind(owner)
    .bind(conversation)
    .bind(GOALS_PER_CONVERSATION as i64 + 1)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    if rows.len() > GOALS_PER_CONVERSATION {
        return Err(ResourceError::Unavailable);
    }
    let total = rows.len() as u64;
    let mut goals = Vec::with_capacity(rows.len());
    for row in rows {
        let Ok(id) = Uuid::parse_str(&row.id) else {
            continue;
        };
        let id = LedgerGoalId(id);
        let mut state = row.state()?;
        let source_failure = row.failure()?;
        if let Some(failure) = &source_failure {
            state
                .blockers
                .push(format!("Waiting for recovery from {}", failure.reason_code));
        }
        if state.status != GoalStatus::Paused && !state.linked_task_ids.is_empty() {
            let linked = serde_json::to_string(&state.linked_task_ids).map_err(unavailable)?;
            let paused: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM ledger_tasks
                  WHERE owner_id=? AND conversation_id=? AND control='paused'
                    AND lifecycle IN ('active','planned') AND id IN (SELECT value FROM json_each(?)))",
            )
            .bind(owner)
            .bind(conversation)
            .bind(linked)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
            if paused {
                state.status = GoalStatus::Paused;
            }
        }
        let decision = super::decisions::latest(c, owner, id).await?;
        let latest_decision = decision.as_ref().map(super::super::rows::ref_of_request);
        let pending_decision = decision.filter(|request| {
            request.state.is_unresolved() && request.expires_ms.is_none_or(|expires| expires > now)
        });
        if let Some(request) = &pending_decision {
            state.next_recommendation.clone_from(&request.recommended);
        }
        let subject = WorkSubject::Goal { id };
        let work_fields = work::summary_fields(c, owner, subject).await?;
        let last_verified_progress = work::progress_on_subject(c, owner, subject, true).await?;
        goals.push(LedgerGoal {
            id,
            state,
            revision: row.revision,
            source_failure,
            last_actor: LedgerActor::parse(&row.last_actor).ok_or(ResourceError::Unavailable)?,
            last_agent_run_id: row
                .last_agent_run_id
                .as_deref()
                .map(Uuid::parse_str)
                .transpose()
                .map_err(unavailable)?,
            pending_decision,
            latest_decision,
            work_fields,
            last_verified_progress,
        });
    }
    Ok(GoalPage {
        goals_enabled,
        goals,
        total,
    })
}

impl Store {
    pub async fn task_center_goals(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<GoalPage> {
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        super::super::task_center::visible_conversation(&mut tx, &owner.to_string(), conversation)
            .await?;
        let result = list(
            &mut tx,
            &owner.to_string(),
            &conversation.to_string(),
            now_ms(),
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(result)
    }

    /// The owner can opt an already enrolled, visible conversation in or out.
    pub async fn set_task_center_goals(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        goals_enabled: bool,
    ) -> Result<bool> {
        let mut tx = self.ledger_owner_scope(credential, owner, true).await?;
        super::super::task_center::visible_conversation(&mut tx, &owner.to_string(), conversation)
            .await?;
        let owner_id = owner.to_string();
        let here = conversation.to_string();
        let statement = if goals_enabled {
            if !enrolled(&mut tx, &owner_id, &here).await? {
                return Err(ResourceError::Conflict("ledger_not_enrolled"));
            }
            "INSERT OR IGNORE INTO ledger_goal_settings(owner_id,conversation_id) VALUES(?,?)"
        } else {
            "DELETE FROM ledger_goal_settings WHERE owner_id=? AND conversation_id=?"
        };
        let changed = sqlx::query(statement)
            .bind(&owner_id)
            .bind(&here)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected()
            > 0;
        if changed {
            let caller = Caller::Owner {
                owner: owner.clone(),
                channel: LedgerChannel::Web,
                source_message: None,
                binding: None,
            };
            let ctx = Ctx {
                caller: &caller,
                owner: owner_id,
                command_id: "goals.setting",
                now: now_ms(),
            };
            let event = if goals_enabled {
                "goals.enabled"
            } else {
                "goals.disabled"
            };
            append(&mut tx, &ctx, &here, None, event, None).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(changed)
    }
}
