//! A web answer continues the work (ORK-886, architecture 7.1 and 15.2).
//!
//! In the transaction of the owner's ledger command, each continuation the
//! command left `pending` (an accepted web answer, or an owner resume that
//! released a paused one) becomes an owner-authored input plus the Core-owned
//! `source-continuation:<event>` window intent. It uses the existing atomic
//! admission of `POST /api/v2/conversations/{id}/messages` with
//! `continuation_source_run_id` (`intake::admit_with_request_source_in`),
//! fenced to the conversation's current Deep run when it continues the
//! asking run's provider and native session (only a real handoff holds it as
//! `source_superseded`); the existing window dispatcher stays the only
//! launcher and checks that fence again at dispatch. No new authority: the
//! input carries only the owner's own answer, admitted with the owner's live
//! session, in a savepoint so a refused admission leaves a visible hold
//! (an owner resume retries it) instead of a lost answer.
use super::command::Fresh;
use super::retire::{retire_input, REPLACED};
use super::rows::{continuation, load_request, load_task, ref_of_continuation};
use super::*;
use crate::intake::{admit_with_request_source_in, IntakeRoute};
use orkestr_v2_application::StoreError;
use orkestr_v2_contracts::{
    InputAuthor, MessageId, MessageInput, RunId, MAX_QUEUED_WINDOW_REQUESTS,
};

/// The continuation step of one fresh owner web command. Returns the
/// conversations whose inbox gained an input (woken after commit).
pub(super) async fn continue_web(
    c: &mut Conn,
    credential: &str,
    owner: &OwnerId,
    command: &LedgerCommand,
    fresh: &mut Fresh,
) -> Result<Vec<ConversationId>> {
    if !fresh.receipt.applied {
        return Ok(Vec::new());
    }
    let receipt = &fresh.receipt;
    let resumed_task = match command {
        LedgerCommand::TaskControl(control) if control.operation == TaskControlOp::Resume => {
            Some(control.task_id)
        }
        LedgerCommand::TaskOwnerEdit(edit)
            if matches!(
                edit.status,
                Some(OwnerTaskStatus::Planned | OwnerTaskStatus::Active)
            ) =>
        {
            Some(edit.task_id)
        }
        _ => None,
    };
    let targets: Vec<(String, Option<Uuid>)> = match (command, resumed_task) {
        (LedgerCommand::RequestRespond(_), _) => match (&receipt.continuation, &receipt.request) {
            (Some(k), Some(r)) if waiting(k.state, k.hold, true) => {
                vec![(k.id.0.to_string(), Some(r.id.0))]
            }
            _ => Vec::new(),
        },
        (_, Some(task)) => {
            let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM ledger_continuations WHERE task_id=? AND owner_id=? AND state='pending' ORDER BY created_ms,id")
                .bind(task.to_string()).bind(&fresh.owner)
                .fetch_all(&mut *c).await.map_err(unavailable)?;
            ids.into_iter().map(|id| (id, None)).collect()
        }
        _ => Vec::new(),
    };
    // A pause, cancel or completion may have retired an input: wake the
    // inbox like the owner's own retirement route does.
    let retiring = match command {
        LedgerCommand::TaskControl(control) => matches!(
            control.operation,
            TaskControlOp::Pause | TaskControlOp::Cancel
        )
        .then_some(control.task_id),
        LedgerCommand::TaskComplete(complete) => Some(complete.task_id),
        LedgerCommand::TaskOwnerEdit(edit)
            if matches!(
                edit.status,
                Some(OwnerTaskStatus::Waiting | OwnerTaskStatus::Done | OwnerTaskStatus::Dropped)
            ) =>
        {
            Some(edit.task_id)
        }
        LedgerCommand::TaskNotATask(undo) => Some(undo.task_id),
        _ => None,
    };
    let mut woken = Vec::new();
    if let Some(task) = retiring {
        let conversation: String = sqlx::query_scalar(
            "SELECT conversation_id FROM ledger_tasks WHERE id=? AND owner_id=?",
        )
        .bind(task.to_string())
        .bind(&fresh.owner)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
        woken.push(ConversationId(
            Uuid::parse_str(&conversation).map_err(unavailable)?,
        ));
    }
    let command_id = receipt.command_id.clone();
    let log = Log {
        owner: &fresh.owner,
        actor: LedgerActor::Owner,
        channel: LedgerChannel::Web,
        command_id: &command_id,
        now: fresh.now,
    };
    let mut first = None;
    for (id, answered) in targets {
        let (k, conversation) = continue_one(c, &log, credential, owner, &id, answered).await?;
        if k.state == ContinuationState::Queued && !woken.contains(&conversation) {
            woken.push(conversation);
        }
        first.get_or_insert(k);
    }
    if first.is_some() {
        fresh.receipt.continuation = first;
    }
    Ok(woken)
}

/// Admit the input of one pending continuation, or hold it with the reason.
async fn continue_one(
    c: &mut Conn,
    log: &Log<'_>,
    credential: &str,
    owner: &OwnerId,
    id: &str,
    answered: Option<Uuid>,
) -> Result<(ContinuationRef, ConversationId)> {
    let k = load(c, log.owner, id).await?;
    let conversation = ConversationId(k.conversation_id);
    if !waiting(k.state, k.hold, answered.is_some()) {
        return Ok((ref_of_continuation(&k), conversation));
    }
    let task = match k.task_id {
        Some(task) => Some(load_task(c, log.owner, task.0).await?),
        None => None,
    };
    // The answer this input carries, and the run that asked for it. A resume
    // carries the task's newest answer and falls back to its latest run.
    let source = match answered {
        Some(request) => Some(request),
        None => newest_answer(c, log.owner, &k).await?,
    };
    let request = match source {
        Some(request) => Some(load_request(c, log.owner, request).await?),
        None => None,
    };
    let run = match request.as_ref().and_then(|r| r.opened_run_id) {
        Some(run) => Some(run),
        None if answered.is_none() => latest_run(c, log.owner, k.task_id).await?,
        None => None,
    };
    let Some(run) = run else {
        return hold(c, log, &k, ContinuationHold::NoSourceRun).await;
    };
    // A retry replaces an earlier input that never ran (its intent was
    // withdrawn); one that started is left to the observer.
    if let Some(stale) = k.message_id {
        let ours: bool = sqlx::query_scalar(
            "SELECT count(*)=1 FROM messages WHERE id=? AND substr(request_key,1,7)='ledger:'",
        )
        .bind(stale.to_string())
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
        let stale = MessageId(stale);
        if !ours || !retire_input(c, owner, &conversation, &stale, REPLACED).await? {
            if k.state == ContinuationState::Pending {
                super::answer_notice::close_answer_notice(c, log, &conversation.to_string(), id)
                    .await?;
            }
            return Ok((ref_of_continuation(&k), conversation));
        }
        sqlx::query("UPDATE ledger_continuations SET message_id=NULL WHERE id=?")
            .bind(id)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
    }
    let run = fence_run(c, log.owner, &conversation, run).await?;
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM execution_window_queue WHERE owner_id=? AND state='queued'",
    )
    .bind(log.owner)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if queued >= i64::from(MAX_QUEUED_WINDOW_REQUESTS) {
        return hold(c, log, &k, ContinuationHold::QueueFull).await;
    }
    let applied = match &request {
        Some(request) => answer(c, log.owner, request.id).await?,
        None => None,
    };
    let generation: i64 = sqlx::query_scalar("SELECT coalesce((SELECT provider_generation FROM conversation_settings WHERE conversation_id=? AND owner_id=?),0)")
        .bind(conversation.to_string()).bind(log.owner)
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    let input = MessageInput {
        client_message_id: input_key(c, log.owner, &k).await?,
        text: render(
            task.as_ref(),
            request.as_ref(),
            applied.as_ref().map(|(_, value)| value),
        ),
    };
    let mut point = sqlx::Connection::begin(&mut *c)
        .await
        .map_err(unavailable)?;
    // Queued before the admission, in its savepoint: Core's dispatch fence,
    // which the admission runs for the new intent, accepts a ledger answer
    // of a queued continuation only (`fence::answer_survives_system_stop`).
    // A refused admission rolls it back with the input.
    sqlx::query("UPDATE ledger_continuations SET state='queued',hold=NULL,updated_ms=? WHERE id=? AND state IN ('pending','held')")
        .bind(log.now).bind(id)
        .execute(&mut *point).await.map_err(unavailable)?;
    let admitted = admit_with_request_source_in(
        &mut point,
        owner,
        &conversation,
        &input,
        None,
        Some(generation),
        Some(&RunId(run)),
        Some(InputAuthor::Owner),
        Some(credential),
        None,
        true,
        IntakeRoute::Internal,
        None,
    )
    .await;
    let refused = match admitted {
        Ok(admission) if !admission.duplicate => {
            point.commit().await.map_err(unavailable)?;
            let message = admission.receipt.message_id.to_string();
            sqlx::query("UPDATE ledger_continuations SET state='queued',hold=NULL,message_id=?,updated_ms=? WHERE id=? AND state='queued'")
                .bind(&message).bind(log.now).bind(id)
                .execute(&mut *c).await.map_err(unavailable)?;
            // The input already is this answer: the WhatsApp binding pass
            // must never consider it as a new owner reply.
            let named = request.as_ref().map(|r| r.id.to_string());
            sqlx::query("INSERT INTO ledger_message_links(owner_id,message_id,conversation_id,binding,request_id,response_id,considered_ms) VALUES(?,?,?,?,?,?,?)")
                .bind(log.owner).bind(&message).bind(conversation.to_string())
                .bind(if named.is_some() { "explicit_ref" } else { "none" })
                .bind(named).bind(applied.as_ref().map(|(response, _)| response))
                .bind(log.now)
                .execute(&mut *c).await.map_err(unavailable)?;
            let entity = conversation.to_string();
            log.append(c, &entity, "continuation", id, 0, "continuation.queued")
                .await?;
            super::answer_notice::close_answer_notice(c, log, &entity, id).await?;
            let k = load(c, log.owner, id).await?;
            return Ok((ref_of_continuation(&k), conversation));
        }
        // A fresh key never replays an earlier input; storage is unsure.
        Ok(_) | Err(StoreError::Unavailable) => return Err(ResourceError::Unavailable),
        Err(StoreError::SourceSuperseded | StoreError::ProviderGenerationMismatch) => {
            ContinuationHold::SourceSuperseded
        }
        // Restricted thread, missing conversation or any other refusal.
        Err(_) => ContinuationHold::ConversationUnavailable,
    };
    point.rollback().await.map_err(unavailable)?;
    hold(c, log, &k, refused).await
}

/// Not yet handed to the scheduler: pending, or (for a new accepted answer
/// that reused it) held for a reason other than a pause. The new answer may
/// come from a newer run whose source still holds, so it is tried again.
fn waiting(state: ContinuationState, hold: Option<ContinuationHold>, answered: bool) -> bool {
    state == ContinuationState::Pending
        || (answered && state == ContinuationState::Held && hold != Some(ContinuationHold::Paused))
}

async fn load(c: &mut Conn, owner: &str, id: &str) -> Result<LedgerContinuation> {
    let row = sqlx::query("SELECT * FROM ledger_continuations WHERE id=? AND owner_id=?")
        .bind(id)
        .bind(owner)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    continuation(&row)
}

async fn hold(
    c: &mut Conn,
    log: &Log<'_>,
    k: &LedgerContinuation,
    hold: ContinuationHold,
) -> Result<(ContinuationRef, ConversationId)> {
    let id = k.id.0.to_string();
    sqlx::query("UPDATE ledger_continuations SET state='held',hold=?,updated_ms=? WHERE id=? AND state IN ('pending','held')")
        .bind(hold.as_str()).bind(log.now).bind(&id)
        .execute(&mut *c).await.map_err(unavailable)?;
    let conversation = ConversationId(k.conversation_id);
    log.append(
        c,
        &conversation.to_string(),
        "continuation",
        &id,
        0,
        "continuation.held",
    )
    .await?;
    Ok((
        ref_of_continuation(&load(c, log.owner, &id).await?),
        conversation,
    ))
}

/// The task's newest applied answer (a resume), else the continuation's own.
async fn newest_answer(c: &mut Conn, owner: &str, k: &LedgerContinuation) -> Result<Option<Uuid>> {
    let newest: Option<String> = match k.task_id {
        Some(task) => sqlx::query_scalar("SELECT id FROM ledger_requests WHERE task_id=? AND owner_id=? AND state IN ('satisfied','declined') AND answer_response_id IS NOT NULL ORDER BY updated_ms DESC,number DESC LIMIT 1")
            .bind(task.to_string()).bind(owner)
            .fetch_optional(&mut *c).await.map_err(unavailable)?,
        None => None,
    };
    match newest {
        Some(id) => Ok(Some(Uuid::parse_str(&id).map_err(unavailable)?)),
        None => Ok(k.request_id.map(|r| r.0)),
    }
}

async fn latest_run(c: &mut Conn, owner: &str, task: Option<LedgerTaskId>) -> Result<Option<Uuid>> {
    let Some(task) = task else {
        return Ok(None);
    };
    let run: Option<String> = sqlx::query_scalar("SELECT run_id FROM ledger_task_runs WHERE task_id=? AND owner_id=? ORDER BY linked_ms DESC,rowid DESC LIMIT 1")
        .bind(task.to_string()).bind(owner)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    run.map(|run| Uuid::parse_str(&run).map_err(unavailable))
        .transpose()
}

/// The request's applied answer: its response id and value.
async fn answer(
    c: &mut Conn,
    owner: &str,
    request: LedgerRequestId,
) -> Result<Option<(String, ResponseValue)>> {
    let row: Option<(String, String)> = sqlx::query_as("SELECT r.id,r.value FROM ledger_responses r JOIN ledger_requests q ON q.answer_response_id=r.id AND q.owner_id=r.owner_id WHERE q.id=? AND q.owner_id=?")
        .bind(request.to_string()).bind(owner)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    row.map(|(id, value)| Ok((id, serde_json::from_str(&value).map_err(unavailable)?)))
        .transpose()
}

/// The run to fence the input to: the conversation's current Deep run when
/// it continues the asking run's provider and native session (later turns on
/// that session are no handoff); otherwise the asking run itself, whose
/// fence then fails as superseded. A current run that a system Stop cut
/// still takes the answer while its session is live
/// (`fence::run_survives_system_stop`); the next turn on that session runs it.
async fn fence_run(
    c: &mut Conn,
    owner: &str,
    conversation: &ConversationId,
    asking: Uuid,
) -> Result<Uuid> {
    let current: Option<String> = sqlx::query_scalar("SELECT l.id FROM production_runs s JOIN production_runs l ON l.owner_id=s.owner_id AND l.conversation_id=s.conversation_id AND l.role='deep' AND l.provider_kind=s.provider_kind AND l.native_session_id IS s.native_session_id WHERE s.id=? AND s.owner_id=? AND s.conversation_id=? AND l.rowid=(SELECT max(x.rowid) FROM production_runs x WHERE x.owner_id=s.owner_id AND x.conversation_id=s.conversation_id AND x.role='deep')")
        .bind(asking.to_string()).bind(owner).bind(conversation.to_string())
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    match current {
        Some(run) => Uuid::parse_str(&run).map_err(unavailable),
        None => Ok(asking),
    }
}

/// `ledger:<continuation>` for its first input, `ledger:<continuation>:r<n>`
/// after `n` earlier ones (a paused input is retired, never re-admitted).
async fn input_key(c: &mut Conn, owner: &str, k: &LedgerContinuation) -> Result<String> {
    let base = format!("ledger:{}", k.id.0);
    // `;` sorts right after `:`, so the range is the key and its `:r<n>` keys.
    let earlier: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE owner_id=? AND conversation_id=? AND request_key>=? AND request_key<?")
        .bind(owner).bind(k.conversation_id.to_string()).bind(&base).bind(format!("{base};"))
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    Ok(match earlier {
        0 => base,
        n => format!("{base}:r{n}"),
    })
}

/// The input text: only the owner's own content (his value, the request
/// ref and revision). The agent reads question, title, after-answer and
/// action summary from the ledger snapshot, never from the owner's input.
pub(super) fn render(
    task: Option<&LedgerTask>,
    request: Option<&LedgerRequest>,
    value: Option<&ResponseValue>,
) -> String {
    match (request, value) {
        (Some(request), Some(value)) => format!(
            "[Task ledger] Answer to {} (revision {}): {}",
            request.short_ref,
            request.revision,
            owner_value(value)
        ),
        _ => format!(
            "[Task ledger] The owner resumed {}.",
            task.map_or("this task", |t| t.short_ref.as_str())
        ),
    }
}

fn owner_value(value: &ResponseValue) -> String {
    let (text, note) = match value {
        ResponseValue::Text { text } => (text.clone(), None),
        ResponseValue::Choice { option, note } => (option.clone(), note.as_deref()),
        ResponseValue::Approval {
            decision,
            action_digest,
            note,
        } => {
            let verb = match decision {
                ApprovalDecision::Approve => "Approved",
                ApprovalDecision::Decline => "Declined",
            };
            let digest = action_digest.get(..12).unwrap_or(action_digest);
            (format!("{verb} (digest {digest})"), note.as_deref())
        }
    };
    match note {
        Some(note) => format!("{text}\nNote: {note}"),
        None => text,
    }
}
