//! The scoped work facade runs inside the existing ledger write transaction.
use super::command::{apply_work_part, Ctx};
use super::*;

pub(super) mod attention;
mod metadata;
mod provenance;
pub(super) use attention::read as attention;
pub(super) use metadata::brief;
pub(super) use provenance::{authority_source, equivalent_task};

pub(super) async fn revision(
    c: &mut Conn,
    owner: &str,
    here: &str,
    run: Uuid,
    scope_message_id: Uuid,
) -> Result<WorkSnapshotRevision> {
    let (ledger, goals, turns, run_disposition, brief, owner_input) = sqlx::query_as(
        "SELECT
          coalesce((SELECT max(sequence) FROM ledger_events WHERE owner_id=?1 AND conversation_id=?2),0),
          coalesce((SELECT max(sequence) FROM ledger_goal_events
                    WHERE owner_id=?1 AND conversation_id=?2 AND event<>?4),0),
          coalesce((SELECT max(sequence) FROM ledger_turn_disposition_events WHERE owner_id=?1 AND conversation_id=?2),0),
          coalesce((SELECT revision FROM ledger_turn_dispositions WHERE owner_id=?1 AND conversation_id=?2 AND run_id=?3),1),
          coalesce((SELECT revision FROM ledger_work_briefs WHERE owner_id=?1 AND conversation_id=?2),0),
          coalesce((SELECT max(m.sequence) FROM messages m JOIN message_authors a ON a.message_id=m.id
                   WHERE m.owner_id=?1 AND m.conversation_id=?2 AND a.author='owner'),0)",
    )
    .bind(owner)
    .bind(here)
    .bind(run.to_string())
    .bind(crate::conversation_resources::goal_footer::EVENT)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    Ok(WorkSnapshotRevision {
        ledger,
        goals,
        turns,
        run_disposition,
        brief,
        owner_input,
        scope_message_id,
    })
}

pub(super) async fn commit(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &WorkCommit,
) -> Result<LedgerReceipt> {
    let Caller::Agent {
        conversation,
        run_id,
        input,
        ..
    } = ctx.caller
    else {
        return Err(ResourceError::Unauthorized);
    };
    if *run_id != command.source_run_id {
        return Err(ResourceError::Conflict("ledger_turn_not_current"));
    }
    let here = conversation.to_string();
    ctx.enter(c, &here).await?;
    let scope = current_work::refresh_scope(c, &ctx.owner, &here, *run_id, *input).await?;
    let before = revision(c, &ctx.owner, &here, *run_id, scope).await?;
    if before != command.expected_work_revision {
        return Err(ResourceError::Conflict("ledger_revision_conflict"));
    }
    if let Some(next) = &command.next {
        command::check_revision(Some(next.expected_revision), before.run_disposition)?;
        if next.input_message_id != *input {
            return Err(ResourceError::Conflict("ledger_turn_not_current"));
        }
    }

    let mut receipt = ctx.receipt("work.commit");
    for (index, change) in command.changes.iter().enumerate() {
        let command_id = part_id(ctx, index);
        let part = ctx.part(&command_id);
        let mut changed = match change {
            WorkChange::FollowOn(change) => {
                provenance::follow_on(c, &part, &here, scope, change).await?
            }
            WorkChange::Brief(change) => metadata::update_brief(c, &part, &here, change).await?,
            WorkChange::Attention(change) => {
                metadata::update_attention(c, &part, &here, change).await?
            }
            WorkChange::Checkpoint(change) => {
                let mut change = change.clone();
                if change.next_step.is_none() {
                    let task = rows::load_task(c, &ctx.owner, change.task_id.0).await?;
                    change.next_step = task.next_step;
                }
                existing(c, &part, LedgerCommand::TaskCheckpoint(change)).await?
            }
            WorkChange::Complete(change) => {
                existing(c, &part, LedgerCommand::TaskComplete(change.clone())).await?
            }
            WorkChange::Fields(change) => {
                existing(c, &part, LedgerCommand::WorkFieldsUpdate(change.clone())).await?
            }
            WorkChange::Evidence(change) => {
                existing(c, &part, LedgerCommand::WorkEvidenceRecord(change.clone())).await?
            }
            WorkChange::Progress(change) => {
                existing(c, &part, LedgerCommand::WorkProgressRecord(change.clone())).await?
            }
            WorkChange::Dependency(change) => {
                existing(c, &part, LedgerCommand::DependencyRecord(change.clone())).await?
            }
            WorkChange::Wait(change) => {
                match existing(c, &part, LedgerCommand::TaskWait(change.clone())).await {
                    Ok(wait) => wait,
                    Err(ResourceError::Conflict("ledger_system_continuations_off")) => {
                        // TaskWait checked scope and range before this policy refusal,
                        // without writing a wait. Keep valid results and record the
                        // refusal in the immutable parent receipt; schedule nothing.
                        let task = rows::load_task(c, &ctx.owner, change.task_id.0).await?;
                        let mut held = part.receipt("task.wait");
                        held.task = Some(rows::ref_of_task(&task));
                        held.note = Some("ledger_system_continuations_off".into());
                        receipt.note = held.note.clone();
                        held
                    }
                    Err(error) => return Err(error),
                }
            }
            WorkChange::OpenRequest(change) => {
                existing(c, &part, LedgerCommand::RequestOpen(change.clone())).await?
            }
            WorkChange::Goal(change) => {
                existing(c, &part, LedgerCommand::GoalUpdate(change.clone())).await?
            }
        };
        if changed.event_sequence == 0 {
            changed.event_sequence = event_sequence(c, &ctx.owner).await?;
        }
        receipt.applied |= changed.applied;
        receipt.changes.push(changed);
    }
    if let Some(next) = &command.next {
        let id = part_id(ctx, command.changes.len());
        let part = ctx.part(&id);
        let mut next = next.clone();
        next.expected_revision = disposition::load(c, &ctx.owner, &run_id.to_string())
            .await?
            .map_or(1, |record| record.revision);
        let next = existing(c, &part, LedgerCommand::TurnDisposition(next)).await?;
        receipt.turn_disposition = next.turn_disposition;
        receipt.applied |= next.applied;
    }
    if !receipt.applied && receipt.note.is_none() {
        receipt.note = Some("unchanged".into());
    }
    Ok(receipt)
}

fn part_id(ctx: &Ctx<'_>, index: usize) -> String {
    format!(
        "{WORK_COMMIT_PART_PREFIX}{}:{index}",
        crate::digest(ctx.command_id)
    )
}

async fn existing(c: &mut Conn, ctx: &Ctx<'_>, command: LedgerCommand) -> Result<LedgerReceipt> {
    apply_work_part(
        c,
        ctx.caller,
        &LedgerCommandEnvelope {
            command_id: ctx.command_id.into(),
            command,
        },
    )
    .await
}
