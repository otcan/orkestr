use super::{command::Ctx, *};
use sqlx::FromRow;

mod all;
mod decisions;
mod history;
mod observations;
mod order;
mod owner;
mod read;
mod sidebar;
mod whatsapp;

pub(super) use decisions::{apply_answer, is_goal_request, propose, verify_answer_route};
pub(super) use observations::record_event;
pub(crate) use order::take_notice;
pub(super) use order::ORDER as GOAL_ORDER;
pub(super) use owner::{authorize_set, set};
pub(crate) use read::enabled;
pub(super) use read::{list, write_setting, LINKED_PAUSE};
pub(super) use whatsapp::apply as apply_whatsapp;

const DISABLED: ResourceError = ResourceError::Conflict("ledger_goals_disabled");

#[derive(FromRow)]
struct StoredGoal {
    id: String,
    state: String,
    source_failure: Option<String>,
    revision: i64,
    last_actor: String,
    last_agent_run_id: Option<String>,
}

impl StoredGoal {
    fn state(&self) -> Result<GoalState> {
        serde_json::from_str(&self.state).map_err(unavailable)
    }

    fn failure(&self) -> Result<Option<GoalFailure>> {
        self.source_failure
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(unavailable)
    }
}

async fn goal(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    id: LedgerGoalId,
) -> Result<Option<StoredGoal>> {
    sqlx::query_as("SELECT id,state,source_failure,revision,last_actor,last_agent_run_id FROM ledger_goals WHERE owner_id=? AND conversation_id=? AND id=?")
        .bind(owner).bind(conversation).bind(id.to_string())
        .fetch_optional(c).await.map_err(unavailable)
}

fn agent_conversation(ctx: &Ctx<'_>) -> Result<String> {
    let Caller::Agent { conversation, .. } = ctx.caller else {
        return Err(ResourceError::Unauthorized);
    };
    Ok(conversation.to_string())
}

pub(super) async fn check_enabled(c: &mut Conn, ctx: &Ctx<'_>) -> Result<()> {
    if !enabled(c, &ctx.owner, &agent_conversation(ctx)?).await? {
        return Err(DISABLED);
    }
    Ok(())
}

fn canonical<T: Ord + Clone>(items: &[T]) -> Vec<T> {
    let mut items = items.to_vec();
    items.sort_unstable();
    items.dedup();
    items
}

async fn verify_evidence(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    evidence: &[GoalEvidence],
) -> Result<()> {
    for item in evidence {
        let (id, query) = match item {
            GoalEvidence::Message { id } => (
                id,
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id=? AND owner_id=? AND conversation_id=?)",
            ),
            GoalEvidence::Run { id } => (
                id,
                "SELECT EXISTS(SELECT 1 FROM production_runs WHERE id=? AND owner_id=? AND conversation_id=?)",
            ),
            GoalEvidence::PullRequest { .. } => continue,
        };
        let belongs: bool = sqlx::query_scalar(query)
            .bind(id.to_string())
            .bind(owner)
            .bind(conversation)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
        if !belongs {
            return Err(ResourceError::Conflict("ledger_goal_evidence_out_of_scope"));
        }
    }
    Ok(())
}

pub(super) async fn update(c: &mut Conn, ctx: &Ctx<'_>, cmd: &GoalUpdate) -> Result<LedgerReceipt> {
    let conversation = agent_conversation(ctx)?;
    let stored = goal(c, &ctx.owner, &conversation, cmd.goal_id).await?;
    let old = match &stored {
        Some(stored) => stored.state()?,
        None => GoalState {
            title: cmd.title.clone().ok_or(ResourceError::NotFound)?,
            ..GoalState::default()
        },
    };
    let membership_change = if let Some(reported) = &cmd.linked_task_ids {
        let assigned = task_ids_for_goal(c, &ctx.owner, cmd.goal_id).await?;
        canonical(reported) != canonical(&assigned)
    } else {
        false
    };
    if old.owner_authored {
        owner::check_agent_update(&old, cmd, membership_change)?;
    }
    if cmd.title.as_ref().is_some_and(|title| *title != old.title) {
        return Err(ResourceError::Conflict("ledger_goal_title_fixed"));
    }
    if old.status == GoalStatus::Paused && cmd.status.is_some_and(|status| status != old.status) {
        return Err(ResourceError::Conflict("ledger_goal_paused"));
    }
    let mut state = old.clone();
    if let Some(status) = cmd.status {
        state.status = status;
    }
    if let Some(owner) = cmd.owner {
        state.owner = owner;
    }
    if let Some(progress) = &cmd.progress {
        state.progress = Some(progress.clone());
    }
    if let Some(step) = &cmd.next_step {
        state.next_recommendation = Some(step.clone());
    }
    if let Some(blockers) = &cmd.blockers {
        if blockers.iter().any(|blocker| blocker.since_ms > ctx.now) {
            return Err(ResourceError::Invalid);
        }
        state.blockers = canonical(blockers)
            .into_iter()
            .map(GoalBlocker::Named)
            .collect();
    }
    if let Some(evidence) = &cmd.evidence {
        state.evidence = canonical(evidence);
        verify_evidence(c, &ctx.owner, &conversation, &state.evidence).await?;
    }
    let mut receipt = ctx.receipt("goal.update");
    if membership_change {
        receipt.note = Some("Use task.set_goal with each task's current expected_revision to change membership. The linked_task_ids field is accepted for compatibility.".into());
    }
    if stored.is_some() && state == old {
        if receipt.note.is_none() {
            receipt.note = Some("unchanged".into());
        }
        return Ok(receipt);
    }
    if let Some(as_of_ms) = cmd.as_of_ms {
        if old.as_of_ms.is_some_and(|last| as_of_ms < last) || as_of_ms > ctx.now {
            return Err(ResourceError::Conflict("ledger_goal_invalid_as_of"));
        }
        state.as_of_ms = Some(as_of_ms);
    } else {
        state.as_of_ms = Some(ctx.now);
    }
    let revision = if let Some(stored) = &stored {
        let failure = stored.failure()?;
        save(c, ctx, stored, &state, failure.as_ref()).await?
    } else {
        let order = order::normalize(c, &ctx.owner, &conversation).await?;
        if order.len() >= GOALS_PER_CONVERSATION {
            return Err(ResourceError::Conflict("ledger_goal_limit"));
        }
        state.priority = Some(order.len() as u32 + 1);
        let inserted = sqlx::query("INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor,last_agent_run_id) VALUES(?,?,?,?,1,'agent',?) ON CONFLICT(id) DO NOTHING")
            .bind(cmd.goal_id.to_string()).bind(&ctx.owner).bind(&conversation)
            .bind(serde_json::to_string(&state).map_err(unavailable)?)
            .bind(ctx.caller.run().map(|id| id.to_string()))
            .execute(&mut *c).await.map_err(unavailable)?;
        if inserted.rows_affected() != 1 {
            return Err(ResourceError::NotFound);
        }
        1
    };
    append(
        c,
        ctx,
        &conversation,
        Some((cmd.goal_id, revision)),
        "goal.updated",
        None,
    )
    .await?;
    receipt.applied = true;
    Ok(receipt)
}

async fn save(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    goal: &StoredGoal,
    state: &GoalState,
    failure: Option<&GoalFailure>,
) -> Result<i64> {
    let failure = failure
        .map(serde_json::to_string)
        .transpose()
        .map_err(unavailable)?;
    // Older readers require the array. Only persist its frozen pre-cutover
    // contents (empty for new goals), along with the backfill marker.
    sqlx::query_scalar(
        "UPDATE ledger_goals SET state=json_patch(json_remove(?,'$.linked_task_ids'),json_object(
             'linked_task_ids',json_extract(state,'$.linked_task_ids'),
             'task_links_backfilled',json_extract(state,'$.task_links_backfilled'))),
         source_failure=?,revision=revision+1,last_actor=?,last_agent_run_id=?
         WHERE id=? AND owner_id=? RETURNING revision",
    )
    .bind(serde_json::to_string(state).map_err(unavailable)?)
    .bind(failure)
    .bind(ctx.caller.actor().as_str())
    .bind(ctx.caller.run().map(|id| id.to_string()))
    .bind(&goal.id)
    .bind(&ctx.owner)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

pub(super) async fn append(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    goal: Option<(LedgerGoalId, i64)>,
    event: &str,
    source: Option<(&str, &str)>,
) -> Result<()> {
    sqlx::query("INSERT INTO ledger_goal_events(owner_id,conversation_id,goal_id,goal_revision,event,command_id,actor,agent_run_id,occurred_ms,source_key,source_fact,channel) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&ctx.owner).bind(conversation).bind(goal.map(|(id, _)| id.to_string()))
        .bind(goal.map_or(0, |(_, rev)| rev)).bind(event).bind(ctx.command_id)
        .bind(ctx.caller.actor().as_str()).bind(ctx.caller.run().map(|id| id.to_string()))
        .bind(ctx.now).bind(source.map(|(key, _)| key)).bind(source.map(|(_, fact)| fact))
        .bind(ctx.caller.channel().as_str())
        .execute(c).await.map_err(unavailable)?;
    Ok(())
}
