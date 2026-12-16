//! Command dispatch ([`ledger_apply`]) and the task commands create,
//! checkpoint and complete. Task control is in `control.rs`, requests in
//! `request.rs` and `respond.rs`.
use super::rows::{load_task, ref_of_task};
use super::task_owner::EditEffect;
use super::*;

/// Everything one command knows about itself.
pub(super) struct Ctx<'a> {
    pub caller: &'a Caller,
    pub command_id: &'a str,
    pub owner: String,
    pub now: i64,
}
impl Ctx<'_> {
    pub(super) fn part<'a>(&'a self, command_id: &'a str) -> Ctx<'a> {
        Ctx {
            caller: self.caller,
            command_id,
            owner: self.owner.clone(),
            now: self.now,
        }
    }

    /// Events in the caller's own name.
    pub fn log(&self) -> Log<'_> {
        Log {
            owner: &self.owner,
            actor: self.caller.actor(),
            channel: self.caller.channel(),
            command_id: self.command_id,
            now: self.now,
        }
    }
    pub fn receipt(&self, kind: &str) -> LedgerReceipt {
        LedgerReceipt {
            changes: Vec::new(),
            turn_disposition: None,
            command_id: self.command_id.to_owned(),
            kind: kind.to_owned(),
            applied: false,
            duplicate: false,
            event_sequence: 0,
            goal_event_sequence: None,
            task: None,
            work: None,
            goal: None,
            request: None,
            staged_question: None,
            unassigned_work: None,
            response: None,
            continuation: None,
            system_continuation: None,
            remaining_blockers: Vec::new(),
            note: None,
            registration_confirmation: None,
        }
    }
    /// The caller may act in `conversation`. An agent sees only its own
    /// conversation (anything else is not found) and only while it is
    /// enrolled; the owner keeps answering, cancelling and completing in an
    /// unenrolled one (so unenrolling or a rollback never locks him out). An
    /// owner caller's own source message must be a verified owner message.
    pub async fn enter(&self, c: &mut Conn, conversation: &str) -> Result<()> {
        match self.caller {
            Caller::Agent {
                conversation: own, ..
            }
            | Caller::Coordinator {
                conversation: own, ..
            } => {
                if own.to_string() != conversation {
                    return Err(ResourceError::NotFound);
                }
                if !enrolled(c, &self.owner, conversation).await? {
                    return Err(ResourceError::Conflict("ledger_not_enrolled"));
                }
            }
            Caller::Owner {
                source_message: Some(message),
                ..
            } => {
                owner_message(c, &self.owner, conversation, *message).await?;
            }
            Caller::Owner { .. } => {}
        }
        Ok(())
    }
    /// An agent caller touching a task links its running Deep run to it.
    pub async fn link(&self, c: &mut Conn, task: LedgerTaskId) -> Result<()> {
        if let Some(run) = self.caller.run() {
            sqlx::query("INSERT OR IGNORE INTO ledger_task_runs(task_id,owner_id,run_id,linked_ms) VALUES(?,?,?,?)")
                .bind(task.to_string()).bind(&self.owner).bind(run.to_string()).bind(self.now)
                .execute(c).await.map_err(unavailable)?;
        }
        Ok(())
    }
}

/// Command kinds available to each authenticated caller. Coordinators can open
/// and cancel their conversation's cards.
fn permitted(caller: &Caller, command: &LedgerCommand) -> Result<()> {
    use LedgerCommand as C;
    match (caller, command) {
        (Caller::Agent { .. }, C::WorkCommit(_)) => Ok(()),
        (_, C::WorkCommit(_)) => Err(ResourceError::Unauthorized),
        (
            Caller::Owner {
                channel: LedgerChannel::Web,
                source_message: None,
                ..
            },
            C::ContinuousGoalPolicy(_),
        )
        | (Caller::Agent { .. }, C::ContinuousGoalResult(_) | C::ContinuousGoalDecide(_)) => Ok(()),
        (
            _,
            C::ContinuousGoalPolicy(_) | C::ContinuousGoalResult(_) | C::ContinuousGoalDecide(_),
        ) => Err(ResourceError::Unauthorized),
        (Caller::Owner { .. }, C::TurnDisposition(_)) => Err(ResourceError::Unauthorized),
        (
            Caller::Owner {
                channel: LedgerChannel::Web,
                source_message: None,
                ..
            },
            C::RequestLinkTask(_),
        ) => Ok(()),
        (_, C::RequestLinkTask(_)) => Err(ResourceError::Unauthorized),
        (_, C::GoalSet(_)) => super::goals::authorize_set(caller),
        (Caller::Coordinator { .. }, C::RequestOpen(_) | C::RequestCancel(_)) => Ok(()),
        (Caller::Coordinator { .. }, _)
        | (
            Caller::Owner { .. },
            C::RequestStage(_) | C::RequestAdoptQuestion(_) | C::WorkUnassigned(_),
        ) => Err(ResourceError::Unauthorized),
        (Caller::Agent { .. }, C::TaskOwnerCreate(_) | C::TaskOwnerEdit(_)) => {
            Err(ResourceError::Unauthorized)
        }
        (Caller::Agent { .. }, C::RequestRespond(_)) => Err(ResourceError::Unauthorized),
        (
            Caller::Owner {
                source_message: Some(_),
                ..
            },
            C::WorkFieldsUpdate(_) | C::WorkEvidenceRecord(_) | C::WorkProgressRecord(_),
        ) => Err(ResourceError::Unauthorized),
        (
            Caller::Owner { .. },
            C::TaskCreate(_)
            | C::TaskCheckpoint(_)
            | C::RequestOpen(_)
            | C::RequestPublish(_)
            | C::RequestBindMessage(_)
            | C::TaskWait(_)
            | C::DependencyRecord(_)
            | C::DependencySatisfy(_)
            | C::GoalUpdate(_)
            | C::GoalPropose(_)
            | C::GoalEvent(_),
        ) => Err(ResourceError::Invalid),
        _ => Ok(()),
    }
}

/// Apply one command inside the caller's transaction (it commits or rolls
/// back). The caller is already authenticated. On `Err` nothing must commit;
/// on `Ok` the receipt is stored and every write is in `tx`.
pub(crate) async fn ledger_apply(
    tx: &mut Transaction<'_, Sqlite>,
    caller: &Caller,
    envelope: &LedgerCommandEnvelope,
) -> Result<LedgerReceipt> {
    match apply_unstored(tx, caller, envelope).await? {
        Applied::Replay(receipt) => Ok(receipt),
        Applied::Fresh(fresh) => fresh.store(tx).await,
    }
}

/// A command whose writes are done but whose receipt is not stored yet, so
/// the owner web path can add the continuation input in the same
/// transaction before the immutable receipt is written.
pub(super) enum Applied {
    /// A repeated command: its stored receipt, nothing written.
    Replay(LedgerReceipt),
    Fresh(Fresh),
}
pub(super) struct Fresh {
    pub receipt: LedgerReceipt,
    pub owner: String,
    pub now: i64,
    pub owner_edit_effect: EditEffect,
    scope: String,
    digest: String,
}
impl Fresh {
    /// Final event sequence, then the stored receipt (immutable from here).
    pub async fn store(mut self, c: &mut Conn) -> Result<LedgerReceipt> {
        self.receipt.event_sequence = event_sequence(c, &self.owner).await?;
        if self.receipt.applied
            && matches!(self.receipt.kind.as_str(), "goal.update" | "goal.event")
        {
            if let Some(conversation) = self.scope.strip_prefix("agent:") {
                self.receipt.goal_event_sequence = sqlx::query_scalar(
                    "SELECT max(sequence) FROM ledger_goal_events WHERE owner_id=? AND conversation_id=?
                      AND command_id=? AND occurred_ms=?",
                ).bind(&self.owner).bind(conversation).bind(&self.receipt.command_id).bind(self.now)
                .fetch_one(&mut *c).await.map_err(unavailable)?;
            }
        }
        store_receipt(
            c,
            &self.owner,
            &self.scope,
            &self.digest,
            &self.receipt,
            self.now,
        )
        .await?;
        Ok(self.receipt)
    }
}

/// [`ledger_apply`] without storing the receipt of a new command.
pub(super) async fn apply_unstored(
    tx: &mut Conn,
    caller: &Caller,
    envelope: &LedgerCommandEnvelope,
) -> Result<Applied> {
    if !envelope.is_valid() {
        return Err(ResourceError::Invalid);
    }
    apply_validated(tx, caller, envelope).await
}

/// A facade part uses a server-reserved id and the same authenticated
/// command path and receipt format as a standalone ledger command.
pub(super) async fn apply_work_part(
    c: &mut Conn,
    caller: &Caller,
    envelope: &LedgerCommandEnvelope,
) -> Result<LedgerReceipt> {
    if !envelope.command.is_valid() || matches!(&envelope.command, LedgerCommand::WorkCommit(_)) {
        return Err(ResourceError::Invalid);
    }
    match apply_validated(c, caller, envelope).await? {
        Applied::Fresh(fresh) => fresh.store(c).await,
        Applied::Replay(receipt) => Ok(receipt),
    }
}

async fn apply_validated(
    c: &mut Conn,
    caller: &Caller,
    envelope: &LedgerCommandEnvelope,
) -> Result<Applied> {
    permitted(caller, &envelope.command)?;
    let ctx = Ctx {
        caller,
        command_id: &envelope.command_id,
        owner: caller.owner().to_string(),
        now: now_ms(),
    };
    use LedgerCommand as C;
    if matches!(
        &envelope.command,
        C::GoalUpdate(_) | C::GoalPropose(_) | C::GoalEvent(_)
    ) {
        super::goals::check_enabled(c, &ctx).await?;
    }
    if let C::WorkUnassigned(command) = &envelope.command {
        super::unassigned_work::authorize(c, &ctx, command).await?;
    }
    let scope = caller.scope();
    let digest = command_digest(&envelope.command)?;
    if let Some(receipt) = replay(c, &ctx.owner, &scope, ctx.command_id, &digest).await? {
        return Ok(Applied::Replay(receipt));
    }
    if matches!(
        (caller, &envelope.command),
        (Caller::Coordinator { .. }, C::RequestOpen(_))
    ) {
        super::coordinator::check_open_rate(c, &ctx, &scope).await?;
    }
    let mut owner_edit_effect = EditEffect::None;
    let receipt = match &envelope.command {
        C::TurnDisposition(command) => super::disposition_record::record(c, &ctx, command).await,
        C::TaskCreate(command) if command.registration.is_some() => {
            super::task_intake::auto_create(c, &ctx, command).await
        }
        C::TaskCreate(command) => task_create(c, &ctx, command).await,
        C::TaskCheckpoint(command) => task_checkpoint(c, &ctx, command).await,
        C::TaskComplete(command) => task_complete(c, &ctx, command).await,
        C::TaskControl(command) => super::control::task_control(c, &ctx, command).await,
        C::RequestOpen(command) => super::request::open(c, &ctx, command).await,
        C::RequestPublish(command) => super::request_publish::publish(c, &ctx, command).await,
        C::RequestAttachSource(command) => super::request_source::attach(c, &ctx, command).await,
        C::RequestStage(command) => super::staged_question::stage(c, &ctx, command).await,
        C::RequestAdoptQuestion(command) => super::request_adoption::adopt(c, &ctx, command).await,
        C::RequestCancel(command) => super::request::cancel(c, &ctx, command).await,
        C::RequestLinkTask(command) => super::request_link::link(c, &ctx, command).await,
        C::RequestRespond(command) => {
            let answer = super::respond::Answer {
                request: command.request_id,
                expected_revision: command.expected_request_revision,
                value: &command.response,
                source: command.source.as_ref(),
                bound_message: None,
            };
            super::respond::respond(c, &ctx, answer).await
        }
        C::RequestBindMessage(command) => {
            let answer = super::respond::Answer {
                request: command.request_id,
                expected_revision: command.expected_request_revision,
                value: &command.response,
                source: None,
                bound_message: Some(command.source_message_id),
            };
            super::respond::respond(c, &ctx, answer).await
        }
        C::TaskWait(command) => super::wait::task_wait(c, &ctx, command).await,
        C::DependencyRecord(command) => super::wait::record(c, &ctx, command).await,
        C::DependencySatisfy(command) => super::satisfy::satisfy(c, &ctx, command).await,
        C::TaskOwnerCreate(command) => super::task_owner::create(c, &ctx, command).await,
        C::TaskOwnerEdit(command) => {
            let (receipt, effect) = super::task_owner::edit(c, &ctx, command).await?;
            owner_edit_effect = effect;
            Ok(receipt)
        }
        C::TaskSetGoal(command) => super::task_links::set_goal(c, &ctx, command).await,
        C::TaskLinkMessage(command) => {
            super::task_links::link_message(c, &ctx, command, true).await
        }
        C::TaskUnlinkMessage(command) => {
            super::task_links::link_message(c, &ctx, command, false).await
        }
        C::TaskNotATask(command) => super::task_intake::undo(c, &ctx, command).await,
        C::ContinuousGoalPolicy(command) => super::continuous::configure(c, &ctx, command).await,
        C::ContinuousGoalResult(command) => super::continuous::result(c, &ctx, command).await,
        C::ContinuousGoalDecide(command) => super::continuous::decide(c, &ctx, command).await,
        C::GoalSet(command) => super::goals::set(c, &ctx, command).await,
        C::GoalUpdate(command) => super::goals::update(c, &ctx, command).await,
        C::GoalPropose(command) => super::goals::propose(c, &ctx, command).await,
        C::GoalEvent(command) => super::goals::record_event(c, &ctx, command).await,
        C::WorkFieldsUpdate(command) => super::work::update_fields(c, &ctx, command).await,
        C::WorkEvidenceRecord(command) => super::work::record_evidence(c, &ctx, command).await,
        C::WorkProgressRecord(command) => super::work::record_progress(c, &ctx, command).await,
        C::WorkUnassigned(command) => super::unassigned_work::record(c, &ctx, command).await,
        C::WorkCommit(command) => Box::pin(super::work_contract::commit(c, &ctx, command)).await,
    }?;
    let now = ctx.now;
    if !matches!(&envelope.command, C::WorkCommit(_)) {
        super::disposition::touch(c, &ctx, &receipt).await?;
    }
    Ok(Applied::Fresh(Fresh {
        receipt,
        owner: ctx.owner,
        now,
        owner_edit_effect,
        scope,
        digest,
    }))
}

pub(super) fn check_revision(expected: Option<i64>, current: i64) -> Result<()> {
    match expected {
        Some(expected) if expected != current => {
            Err(ResourceError::Conflict("ledger_revision_conflict"))
        }
        _ => Ok(()),
    }
}

/// Target of a continuation transition.
pub(super) struct Shift {
    pub state: ContinuationState,
    pub hold: Option<ContinuationHold>,
    pub run: Option<Uuid>,
    pub message: Option<Uuid>,
}
/// Move the task's continuations matching `condition` (SQL on the row) to
/// `shift`, one event each.
pub(super) async fn shift_continuations(
    c: &mut Conn,
    log: &Log<'_>,
    task: &LedgerTask,
    condition: &str,
    shift: Shift,
    event: &str,
) -> Result<()> {
    let ids: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT id FROM ledger_continuations WHERE task_id=? AND owner_id=? AND {condition} ORDER BY created_ms,id"
    ))
    .bind(task.id.to_string())
    .bind(log.owner)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let conversation = task.conversation_id.to_string();
    for id in ids {
        sqlx::query("UPDATE ledger_continuations SET state=?,hold=?,run_id=coalesce(?,run_id),message_id=coalesce(?,message_id),updated_ms=? WHERE id=?")
            .bind(shift.state.as_str()).bind(shift.hold.map(|h| h.as_str()))
            .bind(shift.run.map(|r| r.to_string())).bind(shift.message.map(|m| m.to_string()))
            .bind(log.now).bind(&id)
            .execute(&mut *c).await.map_err(unavailable)?;
        log.append(c, &conversation, "continuation", &id, 0, event)
            .await?;
        if shift.state == ContinuationState::Carried {
            super::answer_notice::close_answer_notice(c, log, &conversation, &id).await?;
        }
    }
    Ok(())
}

/// Cancel every open continuation of a closing task. A queued one is
/// cancelled only with its input retired (`retire.rs`); the returned note
/// says when an input stays.
pub(super) async fn cancel_continuations(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    reason: &'static str,
) -> Result<Option<&'static str>> {
    let shift = Shift {
        state: ContinuationState::Cancelled,
        hold: None,
        run: None,
        message: None,
    };
    let open = "state IN ('pending','held')";
    shift_continuations(c, &ctx.log(), task, open, shift, "continuation.cancelled").await?;
    super::wait::close_waits(c, &ctx.log(), task).await?;
    super::retire::settle_queued(c, ctx, task, super::retire::Settle::Close(reason)).await
}

/// Cancel every unresolved request of a closing task (their answers would
/// only ever be stale).
pub(super) async fn cancel_requests(c: &mut Conn, log: &Log<'_>, task: &LedgerTask) -> Result<()> {
    let rows: Vec<(String, i64)> = sqlx::query_as("SELECT id,revision FROM ledger_requests WHERE task_id=? AND owner_id=? AND state IN ('open','response_received') ORDER BY number")
        .bind(task.id.to_string()).bind(log.owner)
        .fetch_all(&mut *c).await.map_err(unavailable)?;
    let conversation = task.conversation_id.to_string();
    for (id, revision) in rows {
        sqlx::query("UPDATE ledger_requests SET state='cancelled',updated_ms=? WHERE id=?")
            .bind(log.now)
            .bind(&id)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        log.append(
            c,
            &conversation,
            "request",
            &id,
            revision,
            "request.cancelled",
        )
        .await?;
    }
    Ok(())
}

/// Short refs of the task's unresolved blocking requests (except `except`).
pub(super) async fn blockers(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    except: Option<LedgerRequestId>,
) -> Result<Vec<String>> {
    let numbers: Vec<i64> = sqlx::query_scalar("SELECT number FROM ledger_requests WHERE task_id=? AND owner_id=? AND blocking=1 AND state IN ('open','response_received') AND id<>coalesce(?,'') ORDER BY number")
        .bind(task.to_string()).bind(owner).bind(except.map(|r| r.to_string()))
        .fetch_all(c).await.map_err(unavailable)?;
    Ok(numbers.into_iter().map(request_ref).collect())
}

/// The existing task is exactly the one this create describes, including its
/// current lifecycle (a repeat never silently stands for a closed or
/// differently staged task).
fn same_task(task: &LedgerTask, command: &TaskCreate) -> bool {
    task.lifecycle == command.lifecycle.unwrap_or(TaskLifecycle::Active)
        && task.title == command.title
        && task.outcome == command.outcome
        && task.acceptance == command.acceptance
        && task.priority == command.priority.unwrap_or(1)
        && task.deadline_ms == command.deadline_ms
        && task.deadline_timezone == command.deadline_timezone
        && task.parent_task_id == command.parent_task_id
}

pub(super) async fn task_create(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &TaskCreate,
) -> Result<LedgerReceipt> {
    let Caller::Agent { conversation, .. } = ctx.caller else {
        return Err(ResourceError::Invalid);
    };
    let conversation = conversation.to_string();
    ctx.enter(c, &conversation).await?;
    let mut receipt = ctx.receipt("task.create");
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_tasks WHERE owner_id=? AND conversation_id=? AND task_key=?",
    )
    .bind(&ctx.owner)
    .bind(&conversation)
    .bind(&command.task_key)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    if let Some(existing) = existing {
        let task = load_task(
            c,
            &ctx.owner,
            Uuid::parse_str(&existing).map_err(unavailable)?,
        )
        .await?;
        if !same_task(&task, command) {
            return Err(ResourceError::Conflict("ledger_task_key_conflict"));
        }
        ctx.link(c, task.id).await?;
        receipt.task = Some(ref_of_task(&task));
        receipt.note = Some("unchanged".into());
        return Ok(receipt);
    }
    if command.registration.is_none()
        && ["auto:", "intake:", "owner:"]
            .iter()
            .any(|prefix| command.task_key.starts_with(prefix))
    {
        return Err(ResourceError::Invalid);
    }
    if let Some(parent) = command.parent_task_id {
        let parent = load_task(c, &ctx.owner, parent.0).await?;
        if parent.conversation_id.to_string() != conversation {
            return Err(ResourceError::NotFound);
        }
    }
    let task = super::task_owner::insert_task(c, ctx, &conversation, command).await?;
    receipt.applied = true;
    receipt.task = Some(ref_of_task(&task));
    Ok(receipt)
}

async fn task_checkpoint(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &TaskCheckpoint,
) -> Result<LedgerReceipt> {
    let task = load_task(c, &ctx.owner, command.task_id.0).await?;
    let conversation = task.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    if task.lifecycle.is_closed() {
        return Err(ResourceError::Conflict("ledger_task_closed"));
    }
    check_revision(command.expected_revision, task.revision)?;
    sqlx::query("UPDATE ledger_tasks SET checkpoint=?,next_step=?,lifecycle=CASE lifecycle WHEN 'planned' THEN 'active' ELSE lifecycle END,revision=revision+1,updated_ms=? WHERE id=?")
        .bind(&command.checkpoint).bind(&command.next_step).bind(ctx.now).bind(task.id.to_string())
        .execute(&mut *c).await.map_err(unavailable)?;
    let id = task.id.to_string();
    if command.next_step.is_some()
        && task.checkpoint.as_deref() != Some(command.checkpoint.as_str())
    {
        super::work_turn::checkpoint(c, ctx, &conversation, &id, task.revision + 1).await?;
    }
    ctx.log()
        .append(
            c,
            &conversation,
            "task",
            &id,
            task.revision + 1,
            "task.checkpointed",
        )
        .await?;
    ctx.link(c, task.id).await?;
    let task = load_task(c, &ctx.owner, task.id.0).await?;
    let mut receipt = ctx.receipt("task.checkpoint");
    receipt.applied = true;
    receipt.task = Some(ref_of_task(&task));
    Ok(receipt)
}

/// Completion needs evidence and no unresolved blocking request; nothing
/// else ever sets a task completed (a successful run does not).
pub(super) async fn task_complete(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &TaskComplete,
) -> Result<LedgerReceipt> {
    let task = load_task(c, &ctx.owner, command.task_id.0).await?;
    let conversation = task.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    if task.lifecycle.is_closed() {
        return Err(ResourceError::Conflict("ledger_task_closed"));
    }
    check_revision(command.expected_revision, task.revision)?;
    if !blockers(c, &ctx.owner, task.id, None).await?.is_empty() {
        return Err(ResourceError::Conflict("ledger_open_requests"));
    }
    let completion = TaskCompletion {
        summary: command.summary.clone(),
        evidence: command.evidence.clone(),
        reported_by: ctx.caller.actor(),
        run_id: ctx.caller.run(),
        completed_ms: ctx.now,
    };
    sqlx::query("UPDATE ledger_tasks SET lifecycle='completed',completion=?,revision=revision+1,updated_ms=? WHERE id=?")
        .bind(serde_json::to_string(&completion).map_err(unavailable)?).bind(ctx.now).bind(task.id.to_string())
        .execute(&mut *c).await.map_err(unavailable)?;
    let log = ctx.log();
    cancel_requests(c, &log, &task).await?;
    let kept = cancel_continuations(c, ctx, &task, super::retire::COMPLETED).await?;
    log.append(
        c,
        &conversation,
        "task",
        &task.id.to_string(),
        task.revision + 1,
        "task.completed",
    )
    .await?;
    super::goal_completion_fence::record(c, &ctx.owner, &task, task.revision + 1).await?;
    ctx.link(c, task.id).await?;
    let task = load_task(c, &ctx.owner, task.id.0).await?;
    let mut receipt = ctx.receipt("task.complete");
    receipt.applied = true;
    receipt.task = Some(ref_of_task(&task));
    receipt.note = kept.map(Into::into);
    Ok(receipt)
}
