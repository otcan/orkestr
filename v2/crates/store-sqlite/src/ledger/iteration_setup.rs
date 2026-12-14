//! An operator may carry one exact native owner instruction in its own
//! enrolled conversation. It cannot supply an actor, run work, edit an
//! existing goal, unpause a task, or change limits on their own.
use super::command::Ctx;
use super::*;
use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IterationPlan {
    goal: String,
    objective: String,
    task: String,
    done_when: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum IterationSetup {
    DryRun {
        plan: IterationPlan,
    },
    Apply {
        plan: IterationPlan,
        owner_message_id: Uuid,
    },
    Read {
        owner_message_id: Uuid,
    },
}

#[derive(Debug, Serialize)]
pub struct IterationSetupView {
    conversation_id: ConversationId,
    goals_enabled: bool,
    limits: LedgerSystemLimits,
    /// Only returned on a dry run. This text confers no authority by itself.
    required_instruction: Option<String>,
    receipt: Option<LedgerReceipt>,
    /// Current effective membership, distinct from an old success receipt.
    standing_task_eligible: bool,
    max_wakes: Option<u8>,
    wakes_used: Option<u32>,
    hold: Option<String>,
}

const CAP: LedgerSystemLimits = LedgerSystemLimits {
    per_hour: 3,
    per_day: 3,
    max_hops: 3,
};
const STALE: ResourceError = ResourceError::Conflict("ledger_iteration_setup_changed");
const DENIED: ResourceError =
    ResourceError::Conflict("ledger_iteration_setup_owner_instruction_required");

impl IterationPlan {
    fn goal(&self, id: &ConversationId) -> GoalSet {
        GoalSet {
            target: GoalSetTarget::Create {
                conversation_id: id.clone(),
            },
            position: None,
            tell_thread: false,
            fields: GoalFields {
                title: self.goal.clone(),
                objective: self.objective.clone(),
                status: GoalStatus::Active,
                progress: None,
                next_step: None,
            },
        }
    }

    fn task(
        &self,
        id: &ConversationId,
        message: Uuid,
        goal_id: Option<LedgerGoalId>,
    ) -> TaskOwnerCreate {
        TaskOwnerCreate {
            conversation_id: id.clone(),
            title: self.task.clone(),
            done_when: self.done_when.clone(),
            goal_id,
            due_ms: None,
            source_message_ids: vec![message],
            origin: TaskLinkOrigin::Intake,
            start_now: true,
        }
    }

    fn validate(&self, id: &ConversationId) -> Result<()> {
        if !LedgerCommand::GoalSet(self.goal(id)).is_valid()
            || !valid_ledger_text(&self.task, LEDGER_TITLE_MAX)
            || !valid_ledger_text(&self.done_when, LEDGER_TEXT_MAX)
            || [&self.goal, &self.objective, &self.task, &self.done_when]
                .iter()
                .any(|s| s.trim() != *s || s.chars().any(char::is_control))
        {
            return Err(ResourceError::Invalid);
        }
        Ok(())
    }

    fn digest(&self, id: &ConversationId, service: &str) -> Result<String> {
        Ok(crate::digest(
            &serde_json::to_string(&("iteration-setup-v1", id, service, self, CAP))
                .map_err(unavailable)?,
        ))
    }
}

async fn inspect(
    c: &mut Conn,
    owner: &str,
    id: &ConversationId,
    receipt: Option<LedgerReceipt>,
) -> Result<IterationSetupView> {
    let here = id.to_string();
    let goals_enabled = goals::enabled(c, owner, &here).await?;
    let (limits, _) = system_limits::limits_in(c, owner, &here).await?;
    let mut eligible = false;
    let mut policy = None;
    if let Some(ref r) = receipt {
        let goal = r.goal.as_ref().ok_or(ResourceError::Unavailable)?.id;
        let task = r.task.as_ref().ok_or(ResourceError::Unavailable)?.id;
        policy = continuous::read(c, owner, goal, now_ms())
            .await?
            .filter(|p| p.task_id == task);
        eligible = goals_enabled
            && !limits.disabled()
            && policy
                .as_ref()
                .is_some_and(|p| p.hold.is_none() && p.wakes_used < u32::from(p.max_wakes))
            && continuous::standing_tasks(c, owner, goal)
                .await?
                .contains(&task);
    }
    Ok(IterationSetupView {
        conversation_id: id.clone(),
        goals_enabled,
        limits,
        required_instruction: None,
        receipt,
        standing_task_eligible: eligible,
        max_wakes: policy.as_ref().map(|p| p.max_wakes),
        wakes_used: policy.as_ref().map(|p| p.wakes_used),
        hold: policy.and_then(|p| p.hold),
    })
}

// Bind the exact text to the installed credential and current disable/Stop
// generation. A fresh preview cannot revive a previous authorization.
async fn preview(
    c: &mut Conn,
    owner: &str,
    id: &ConversationId,
    plan: &IterationPlan,
    digest: &str,
) -> Result<String> {
    let here = id.to_string();
    let (enrolled, limits, stop, busy): (i64, i64, i64, bool) = sqlx::query_as(
        "SELECT n.enrolled_ms,l.updated_ms,
        (SELECT coalesce(max(e.sequence),0) FROM production_stop_boundaries s JOIN events e ON e.id=s.event_id
         WHERE s.owner_id=?1 AND s.conversation_id=?2),
        EXISTS(SELECT 1 FROM ledger_goal_settings WHERE owner_id=?1 AND conversation_id=?2)
        OR EXISTS(SELECT 1 FROM ledger_goals WHERE owner_id=?1 AND conversation_id=?2)
        OR EXISTS(SELECT 1 FROM ledger_tasks WHERE owner_id=?1 AND conversation_id=?2 AND lifecycle NOT IN ('completed','cancelled'))
        OR EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=?1 AND conversation_id=?2 AND state IN ('open','response_received'))
        OR EXISTS(SELECT 1 FROM ledger_system_continuations WHERE owner_id=?1 AND conversation_id=?2 AND state IN ('scheduled','admitted'))
        FROM ledger_enrollments n JOIN ledger_system_limits l USING(owner_id,conversation_id)
        WHERE n.owner_id=?1 AND n.conversation_id=?2 AND l.per_hour=0 AND l.per_day=0 AND l.max_hops=0",
    )
        .bind(owner).bind(&here).fetch_optional(c).await.map_err(unavailable)?.ok_or(STALE)?;
    if busy {
        return Err(STALE);
    }
    let proof = crate::digest(&format!("{digest}:{enrolled}:{limits}:{stop}"));
    Ok(format!("Authorize iteration setup in this chat only.\nGoal: {}\nDone when: {}\nStanding task: {}\nTask done when: {}\nEnable goals and automatic follow-ups. Limit 3 per hour, day, chain and lifetime. No launch.\nPlan {proof}",
        plan.goal,plan.objective,plan.task,plan.done_when))
}

const GRANT_SCOPE: &str = "iteration-grant";

impl IterationPlan {
    /// Called only inside password-verified credential issuance. Bind the
    /// opt-in to a single plan, credential, conversation and Stop generation.
    /// No pre-existing card credential acquires this authority on upgrade.
    pub(crate) async fn grant(
        &self,
        c: &mut Conn,
        owner: &str,
        id: &ConversationId,
        service: &str,
    ) -> Result<()> {
        self.validate(id)?;
        task_center::visible_conversation(c, owner, id).await?;
        let caller = Caller::Owner {
            owner: OwnerId(owner.parse().map_err(unavailable)?),
            channel: LedgerChannel::Web,
            source_message: None,
            binding: None,
        };
        goals::authorize_set(&caller)?;
        let ctx = Ctx {
            caller: &caller,
            owner: owner.to_string(),
            command_id: service,
            now: now_ms(),
        };
        ctx.enter(c, &id.to_string()).await?;
        let instruction = preview(c, owner, id, self, &self.digest(id, service)?).await?;
        let mut grant = ctx.receipt("iteration.grant");
        grant.applied = true;
        grant.event_sequence = event_sequence(c, owner).await?;
        store_receipt(
            c,
            owner,
            GRANT_SCOPE,
            &crate::digest(&instruction),
            &grant,
            ctx.now,
        )
        .await
    }
}

async fn authorized_preview(
    c: &mut Conn,
    owner: &str,
    id: &ConversationId,
    plan: &IterationPlan,
    digest: &str,
    grant: &str,
) -> Result<String> {
    let required = preview(c, owner, id, plan, digest).await?;
    if crate::digest(&required) != grant {
        return Err(DENIED);
    }
    Ok(required)
}

impl Store {
    pub async fn coordinator_iteration_setup(
        &self,
        secret: &str,
        id: &ConversationId,
        request: IterationSetup,
    ) -> Result<IterationSetupView> {
        let write = matches!(request, IterationSetup::Apply { .. });
        let (mut tx, operator) = self.ledger_coordinator_scope(secret, id, write).await?;
        let owner = operator.owner().to_string();
        task_center::visible_conversation(&mut tx, &owner, id).await?;
        let (service, grant): (String, String) = sqlx::query_as(
            "SELECT s.id,r.digest FROM service_credentials s
             JOIN ledger_command_receipts r ON r.owner_id=s.owner_id AND r.command_id=s.id
             WHERE s.token_hash=? AND s.owner_id=? AND s.conversation_scope=?
               AND r.scope=? AND r.kind='iteration.grant'",
        )
        .bind(crate::digest(secret))
        .bind(&owner)
        .bind(id.to_string())
        .bind(GRANT_SCOPE)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?
        .ok_or(ResourceError::Unauthorized)?;
        let result = match request {
            IterationSetup::DryRun { plan } => {
                plan.validate(id)?;
                let mut view = inspect(&mut tx, &owner, id, None).await?;
                view.required_instruction = Some(
                    authorized_preview(
                        &mut tx,
                        &owner,
                        id,
                        &plan,
                        &plan.digest(id, &service)?,
                        &grant,
                    )
                    .await?,
                );
                view
            }
            IterationSetup::Read { owner_message_id } => {
                let scope = receipt_scope(id, &service);
                let row: String = sqlx::query_scalar(
                    "SELECT receipt FROM ledger_command_receipts WHERE owner_id=? AND scope=? AND command_id=?",
                )
                    .bind(&owner).bind(scope).bind(format!("setup:{owner_message_id}"))
                    .fetch_optional(&mut *tx).await.map_err(unavailable)?.ok_or(ResourceError::NotFound)?;
                inspect(
                    &mut tx,
                    &owner,
                    id,
                    Some(serde_json::from_str(&row).map_err(unavailable)?),
                )
                .await?
            }
            IterationSetup::Apply {
                plan,
                owner_message_id,
            } => {
                plan.validate(id)?;
                let receipt = apply(
                    &mut tx,
                    &operator,
                    id,
                    &service,
                    &plan,
                    owner_message_id,
                    &grant,
                )
                .await?;
                inspect(&mut tx, &owner, id, Some(receipt)).await?
            }
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(result)
    }
}

fn receipt_scope(id: &ConversationId, service: &str) -> String {
    format!("iteration:{}", crate::digest(&format!("{id}:{service}")))
}

async fn apply(
    c: &mut Conn,
    operator: &Caller,
    id: &ConversationId,
    service: &str,
    plan: &IterationPlan,
    message: Uuid,
    grant: &str,
) -> Result<LedgerReceipt> {
    let owner = operator.owner().to_string();
    let here = id.to_string();
    let key = format!("setup:{message}");
    let scope = receipt_scope(id, service);
    let digest = plan.digest(id, service)?;
    if let Some(record) = replay(c, &owner, &scope, &key, &digest).await? {
        return Ok(record);
    }
    let required = authorized_preview(c, &owner, id, plan, &digest, grant).await?;
    let found = owner_message(c, &owner, &here, message).await?;
    let input = source::task_input(c, message, &found)
        .await?
        .ok_or(DENIED)?;
    let now = now_ms();
    if !found.exact_setup_instruction(&required)
        || input.text != required
        || input.context.is_some()
        || !input
            .accepted_ms
            .is_some_and(|at| (now - 900_000..=now).contains(&at))
    {
        return Err(DENIED);
    }
    // A later owner input may withdraw or change the instruction. Never
    // infer approval from a quote, a retry, an edit, or an earlier plan.
    let latest: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages m
        WHERE m.id=?1 AND m.owner_id=?2 AND m.conversation_id=?3
        AND NOT EXISTS(SELECT 1 FROM message_retries WHERE message_id=m.id)
        AND NOT EXISTS(SELECT 1 FROM message_reply_to WHERE message_id=m.id)
        AND NOT EXISTS(SELECT 1 FROM ledger_task_message_links WHERE message_id=m.id)
        AND NOT EXISTS(SELECT 1 FROM messages n JOIN message_authors a ON a.message_id=n.id
            WHERE n.owner_id=?2 AND n.conversation_id=?3 AND n.sequence>m.sequence AND a.author='owner'))",
    )
        .bind(message.to_string()).bind(&owner).bind(&here).fetch_one(&mut *c).await.map_err(unavailable)?;
    if !latest {
        return Err(DENIED);
    }

    // Same native owner attribution as the task intake, plus a separate
    // coordinator execution event and credential-scoped replay receipt.
    let author = Caller::Owner {
        owner: operator.owner().clone(),
        channel: input.channel,
        source_message: Some(message),
        binding: None,
    };
    let ctx = Ctx {
        caller: &author,
        owner: owner.clone(),
        command_id: &key,
        now,
    };
    ctx.enter(c, &here).await?;
    goals::write_setting(c, &ctx, &here, true).await?;
    system_limits::write_limits(c, &owner, &here, Some(&CAP), now).await?;
    let goal = goals::set(c, &ctx, &plan.goal(id))
        .await?
        .goal
        .ok_or(ResourceError::Unavailable)?;
    let action = plan.task(id, message, Some(goal.id));
    if !LedgerCommand::TaskOwnerCreate(action.clone()).is_valid() {
        return Err(ResourceError::Invalid);
    }
    let task = task_owner::create(c, &ctx, &action)
        .await?
        .task
        .ok_or(ResourceError::Unavailable)?;
    let policy = ContinuousGoalPolicy {
        goal_id: goal.id,
        task_id: task.id,
        expected_goal_revision: goal.revision,
        expected_policy_revision: 0,
        max_wakes: 3,
    };
    if !LedgerCommand::ContinuousGoalPolicy(policy.clone()).is_valid() {
        return Err(ResourceError::Invalid);
    }
    continuous::configure(c, &ctx, &policy).await?;
    let execution = Ctx {
        caller: operator,
        owner: owner.clone(),
        command_id: &key,
        now,
    };
    execution
        .log()
        .append(
            c,
            &here,
            "task",
            &task.id.to_string(),
            task.revision,
            "task.iteration_setup",
        )
        .await?;
    let mut record = execution.receipt("iteration.setup");
    record.goal = Some(goal);
    record.task = Some(task);
    record.applied = true;
    record.event_sequence = event_sequence(c, &owner).await?;
    store_receipt(c, &owner, &scope, &digest, &record, now).await?;
    Ok(record)
}
