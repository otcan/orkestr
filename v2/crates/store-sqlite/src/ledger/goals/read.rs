use super::*;

// Keep the facts used to rank the global list and populate both read models
// in sync. A linked task pause overrides the recorded status.
pub(in crate::ledger) const LINKED_PAUSE: &str = "EXISTS(SELECT 1 FROM ledger_task_goal_links l
        JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=l.owner_id
        WHERE l.owner_id=g.owner_id AND l.goal_id=g.id
        AND t.conversation_id=g.conversation_id AND t.control='paused'
        AND t.lifecycle IN ('active','planned'))";

pub(super) const LATEST_PROPOSAL: &str =
    "(SELECT r.id FROM ledger_goal_proposals p JOIN ledger_requests r ON r.id=p.request_id
      WHERE p.goal_id=g.id AND r.owner_id=g.owner_id ORDER BY r.number DESC LIMIT 1)";

pub(super) fn columns() -> String {
    format!(
        "g.id,g.state,g.source_failure,g.revision,g.last_actor,g.last_agent_run_id,
        {LINKED_PAUSE} AS linked_paused,{LATEST_PROPOSAL} AS request_id,
        (SELECT occurred_ms FROM ledger_goal_events e WHERE e.owner_id=g.owner_id AND e.goal_id=g.id
         ORDER BY e.sequence DESC LIMIT 1) AS updated_ms"
    )
}

#[derive(FromRow)]
pub(super) struct GoalRead {
    #[sqlx(flatten)]
    goal: StoredGoal,
    linked_paused: bool,
    request_id: Option<String>,
    updated_ms: Option<i64>,
}

impl GoalRead {
    pub(super) async fn project(self, c: &mut Conn, owner: &str, now: i64) -> Result<LedgerGoal> {
        let row = self.goal;
        let id = LedgerGoalId(Uuid::parse_str(&row.id).map_err(unavailable)?);
        let mut state = row.state()?;
        // Legacy goal JSON can retain an earlier reported task list. Project
        // the current task assignments, including owner reassignment/unlink,
        // without changing the authored goal, its revision or link authority.
        state.linked_task_ids = super::super::task_links::task_ids_for_goal(c, owner, id).await?;
        // Delivery is internal bookkeeping. Goal readers follow the original goal.set event.
        state.notify_revision = None;
        let source_failure = row.failure()?;
        if let Some(failure) = &source_failure {
            state.blockers.push(GoalBlocker::Legacy(format!(
                "Waiting for recovery from {}",
                failure.reason_code
            )));
        }
        let original_status = state.status;
        let original_next_step = state.next_recommendation.clone();
        if self.linked_paused {
            state.status = GoalStatus::Paused;
        }
        let decision = match self.request_id {
            Some(id) => {
                let id = Uuid::parse_str(&id).map_err(unavailable)?;
                Some(super::super::rows::load_request(c, owner, id).await?)
            }
            None => None,
        };
        let latest_decision = decision.as_ref().map(super::super::rows::ref_of_request);
        let pending_decision = decision.filter(|request| {
            request.state.is_unresolved() && request.expires_ms.is_none_or(|expires| expires > now)
        });
        if let Some(request) = &pending_decision {
            state.next_recommendation.clone_from(&request.recommended);
        }
        let recorded = (state.status != original_status || pending_decision.is_some()).then_some(
            GoalRecordedFields {
                status: original_status,
                next_step: original_next_step,
            },
        );
        let subject = WorkSubject::Goal { id };
        let work_fields = work::summary_fields(c, owner, subject).await?;
        let last_verified_progress = work::progress_on_subject(c, owner, subject, true).await?;
        let continuous_task_options = if state.owner_authored
            && state.status == GoalStatus::Active
            && source_failure.is_none()
        {
            super::super::continuous::standing_tasks(c, owner, id).await?
        } else {
            Vec::new()
        };
        let continuous = super::super::continuous::read(c, owner, id, now).await?;
        let kind = continuous
            .as_ref()
            .filter(|status| status.hold.as_deref() != Some("continuous_execution_result_missing"))
            .and_then(|status| status.latest.as_ref())
            .map_or(IterationKind::Unknown, |pass| pass.kind);
        Ok(LedgerGoal {
            id,
            state,
            kind,
            revision: row.revision,
            updated_ms: self.updated_ms,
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
            recorded,
            work_fields,
            last_verified_progress,
            completion_check: None,
            continuous_task_options,
            continuous,
        })
    }
}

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
    let rows: Vec<GoalRead> = sqlx::query_as(&format!(
        "SELECT {} FROM ledger_goals g
         WHERE g.owner_id=? AND g.conversation_id=? ORDER BY {} LIMIT ?",
        columns(),
        super::order::ORDER,
    ))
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
        if Uuid::parse_str(&row.goal.id).is_err() {
            continue;
        }
        let mut goal = row.project(c, owner, now).await?;
        goal.state.priority = Some(goals.len() as u32 + 1);
        goals.push(goal);
    }
    Ok(GoalPage {
        brief: None,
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
        let owner = owner.to_string();
        super::super::task_center::visible_conversation(&mut tx, &owner, conversation).await?;
        let here = conversation.to_string();
        let observed = now_ms();
        let mut result = list(&mut tx, &owner, &here, observed).await?;
        let participating = enrolled(&mut tx, &owner, &here).await?;
        if self.goal_completion_pilot.as_deref() == Some(conversation)
            && result.goals_enabled
            && participating
        {
            for goal in &mut result.goals {
                super::super::goal_completion::disposition::attach(&mut tx, &owner, &here, goal)
                    .await;
            }
        }
        if participating && (result.goals_enabled || result.goals.is_empty()) {
            result.brief = Some(
                super::super::brief::read(&mut tx, &owner, &here, observed, &result.goals).await?,
            );
        }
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
        let caller = Caller::Owner {
            owner: owner.clone(),
            channel: LedgerChannel::Web,
            source_message: None,
            binding: None,
        };
        let ctx = Ctx {
            caller: &caller,
            owner: owner.to_string(),
            command_id: "goals.setting",
            now: now_ms(),
        };
        let changed =
            write_setting(&mut tx, &ctx, &conversation.to_string(), goals_enabled).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(changed)
    }
}

pub(in crate::ledger) async fn write_setting(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    here: &str,
    enabled: bool,
) -> Result<bool> {
    if !ctx.caller.is_owner() {
        return Err(ResourceError::Unauthorized);
    }
    let statement = if enabled {
        if !enrolled(c, &ctx.owner, here).await? {
            return Err(ResourceError::Conflict("ledger_not_enrolled"));
        }
        "INSERT OR IGNORE INTO ledger_goal_settings(owner_id,conversation_id) VALUES(?,?)"
    } else {
        "DELETE FROM ledger_goal_settings WHERE owner_id=? AND conversation_id=?"
    };
    let changed = sqlx::query(statement)
        .bind(&ctx.owner)
        .bind(here)
        .execute(&mut *c)
        .await
        .map_err(unavailable)?
        .rows_affected()
        > 0;
    if changed {
        let event = if enabled {
            "goals.enabled"
        } else {
            "goals.disabled"
        };
        append(c, ctx, here, None, event, None).await?;
    }
    Ok(changed)
}
