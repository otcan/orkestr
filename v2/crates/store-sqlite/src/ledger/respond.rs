//! `request.respond` (owner) and `request.bind_message` (agent binding a
//! verified owner message), and the continuation an accepted answer creates.
//!
//! Every well-formed answer is kept as a response row, also when it is not
//! applied (duplicate, conflict, stale); only `accepted` changes the request.
//! An accepted answer makes the task eligible again once no other blocking
//! request remains: one continuation per eligibility epoch, carried by the
//! owner's own message when there is one, otherwise pending (web).
use super::command::{blockers, Ctx};
use super::rows::{
    continuation, load_request, load_task, ref_of_continuation, ref_of_request, ref_of_task,
};
use super::*;

pub(super) struct Answer<'a> {
    pub request: LedgerRequestId,
    pub expected_revision: i64,
    pub value: &'a ResponseValue,
    /// `request.bind_message`: the owner's message the agent binds.
    pub bound_message: Option<Uuid>,
}

/// How the response is recorded (always as the owner's answer).
struct Recorder {
    channel: LedgerChannel,
    source_message: Option<Uuid>,
    binding: Option<MessageBinding>,
}

/// Largest stored response value (the column's CHECK).
const VALUE_MAX: usize = 8_192;

pub(super) async fn respond(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    answer: Answer<'_>,
) -> Result<LedgerReceipt> {
    let request = load_request(c, &ctx.owner, answer.request.0).await?;
    let conversation = request.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    let (kind, recorder) = match (ctx.caller, answer.bound_message) {
        (
            Caller::Owner {
                channel,
                source_message,
                binding,
                ..
            },
            None,
        ) => (
            "request.respond",
            Recorder {
                channel: *channel,
                source_message: *source_message,
                binding: *binding,
            },
        ),
        (Caller::Agent { .. }, Some(message)) => (
            "request.bind_message",
            bind_checks(c, ctx, &request, message).await?,
        ),
        _ => return Err(ResourceError::Invalid),
    };
    if !answer.value.fits(request.kind) {
        return Err(ResourceError::Invalid);
    }
    if let ResponseValue::Choice { option, .. } = answer.value {
        if !request.options.iter().any(|o| &o.key == option) {
            return Err(ResourceError::Invalid);
        }
    }
    let value = serde_json::to_string(answer.value).map_err(unavailable)?;
    if value.len() > VALUE_MAX {
        return Err(ResourceError::Invalid);
    }
    let task = match request.task_id {
        Some(task) => Some(load_task(c, &ctx.owner, task.0).await?),
        None => None,
    };
    let log = Log {
        owner: &ctx.owner,
        actor: LedgerActor::Owner,
        channel: recorder.channel,
        command_id: ctx.command_id,
        now: ctx.now,
    };
    let (validation, note) = outcome(c, &log, &request, task.as_ref(), &answer).await?;
    let response_id = Uuid::new_v4();
    sqlx::query("INSERT INTO ledger_responses(id,owner_id,request_id,request_revision,actor,channel,source_message_id,binding,value,validation,note,command_id,created_ms) VALUES(?,?,?,?,'owner',?,?,?,?,?,?,?,?)")
        .bind(response_id.to_string()).bind(&ctx.owner).bind(request.id.to_string()).bind(answer.expected_revision)
        .bind(recorder.channel.as_str()).bind(recorder.source_message.map(|m| m.to_string()))
        .bind(recorder.binding.map(|b| b.as_str())).bind(&value).bind(validation.as_str()).bind(&note)
        .bind(ctx.command_id).bind(ctx.now)
        .execute(&mut *c).await.map_err(unavailable)?;
    let id = response_id.to_string();
    log.append(
        c,
        &conversation,
        "response",
        &id,
        answer.expected_revision,
        "response.recorded",
    )
    .await?;
    let mut receipt = ctx.receipt(kind);
    receipt.response = Some(ResponseRef {
        id: LedgerResponseId(response_id),
        validation,
    });
    receipt.note = note;
    match validation {
        ResponseValidation::Accepted => {
            let declined = matches!(
                answer.value,
                ResponseValue::Approval {
                    decision: ApprovalDecision::Decline,
                    ..
                }
            );
            let state = if declined {
                RequestState::Declined
            } else {
                RequestState::Satisfied
            };
            sqlx::query(
                "UPDATE ledger_requests SET state=?,answer_response_id=?,updated_ms=? WHERE id=?",
            )
            .bind(state.as_str())
            .bind(&id)
            .bind(ctx.now)
            .bind(request.id.to_string())
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
            let event = format!("request.{}", state.as_str());
            log.append(
                c,
                &conversation,
                "request",
                &request.id.to_string(),
                request.revision,
                &event,
            )
            .await?;
            let (continuation, remaining) = continue_after(
                c,
                &log,
                &request,
                task.as_ref(),
                response_id,
                recorder.source_message,
            )
            .await?;
            receipt.applied = true;
            receipt.continuation = continuation;
            receipt.remaining_blockers = remaining;
        }
        ResponseValidation::Duplicate => {
            receipt.continuation = applied_continuation(c, &ctx.owner, &request).await?;
        }
        _ => {}
    }
    if let Some(task) = request.task_id {
        ctx.link(c, task).await?;
        receipt.task = Some(ref_of_task(&load_task(c, &ctx.owner, task.0).await?));
    }
    let request = load_request(c, &ctx.owner, request.id.0).await?;
    receipt.request = Some(ref_of_request(&request));
    Ok(receipt)
}

/// An agent may bind only a verified owner message of the request's
/// conversation, accepted after the request's current revision was opened;
/// an approval also needs the request's `R-n` in the message, or the request
/// must be the conversation's only unresolved one.
async fn bind_checks(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    request: &LedgerRequest,
    message: Uuid,
) -> Result<Recorder> {
    let conversation = request.conversation_id.to_string();
    let found = owner_message(c, &ctx.owner, &conversation, message).await?;
    // The input a web answer admitted already is that answer: it never
    // answers another request.
    if is_ledger_input(c, message).await? {
        return Err(ResourceError::Conflict("ledger_source_is_answer"));
    }
    let revised: i64 = sqlx::query_scalar("SELECT coalesce(max(occurred_ms),?) FROM ledger_events WHERE owner_id=? AND entity='request' AND entity_id=? AND event IN ('request.opened','request.revised')")
        .bind(request.updated_ms).bind(&ctx.owner).bind(request.id.to_string())
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if !found.accepted_ms.is_some_and(|accepted| accepted > revised) {
        return Err(ResourceError::Conflict("ledger_source_too_old"));
    }
    if request.kind == RequestKind::Approval && !names_request(&found.text, &request.short_ref) {
        let unresolved: Vec<String> = sqlx::query_scalar("SELECT id FROM ledger_requests WHERE owner_id=? AND conversation_id=? AND state IN ('open','response_received') LIMIT 2")
            .bind(&ctx.owner).bind(&conversation)
            .fetch_all(&mut *c).await.map_err(unavailable)?;
        if unresolved != [request.id.to_string()] {
            return Err(ResourceError::Conflict("ledger_binding_ambiguous"));
        }
    }
    Ok(Recorder {
        channel: if found.machine {
            LedgerChannel::Whatsapp
        } else {
            LedgerChannel::Web
        },
        source_message: Some(message),
        binding: Some(MessageBinding::AgentProposed),
    })
}

async fn is_ledger_input(c: &mut Conn, message: Uuid) -> Result<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages WHERE id=? AND substr(request_key,1,7)='ledger:'",
    )
    .bind(message.to_string())
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    Ok(n != 0)
}

/// Whether `text` names the request reference as a word (case-insensitive).
pub(super) fn names_request(text: &str, short_ref: &str) -> bool {
    let wanted = parse_request_ref(short_ref);
    wanted.is_some()
        && text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
            .any(|word| parse_request_ref(word) == wanted)
}

/// Validation of one answer, in rule order. Expiry is observed here: the
/// request moves to `expired` (as a system event) and the answer is stale.
async fn outcome(
    c: &mut Conn,
    log: &Log<'_>,
    request: &LedgerRequest,
    task: Option<&LedgerTask>,
    answer: &Answer<'_>,
) -> Result<(ResponseValidation, Option<String>)> {
    use ResponseValidation as V;
    let stale = |note: &str| Ok((V::Stale, Some(note.to_owned())));
    match request.state {
        RequestState::Satisfied | RequestState::Declined => {
            let applied: Option<String> = sqlx::query_scalar("SELECT r.value FROM ledger_responses r JOIN ledger_requests q ON q.answer_response_id=r.id AND q.owner_id=r.owner_id WHERE q.id=? AND q.owner_id=?")
                .bind(request.id.to_string()).bind(log.owner)
                .fetch_optional(&mut *c).await.map_err(unavailable)?;
            let applied: Option<ResponseValue> = applied
                .map(|value| serde_json::from_str(&value).map_err(unavailable))
                .transpose()?;
            return Ok(if applied.as_ref() == Some(answer.value) {
                (V::Duplicate, Some("already_applied".into()))
            } else {
                (V::Conflict, Some("request_already_answered".into()))
            });
        }
        RequestState::Cancelled | RequestState::Superseded | RequestState::Expired => {
            return stale(&format!("request_{}", request.state.as_str()));
        }
        RequestState::Open | RequestState::ResponseReceived => {}
    }
    match task.map(|t| t.lifecycle) {
        Some(TaskLifecycle::Cancelled) => return stale("task_cancelled"),
        Some(TaskLifecycle::Completed) => return stale("task_completed"),
        _ => {}
    }
    if answer.expected_revision != request.revision {
        return stale("request_revised");
    }
    if let ResponseValue::Approval { action_digest, .. } = answer.value {
        if request.action.as_ref().map(|a| &a.digest) != Some(action_digest) {
            return stale("action_changed");
        }
    }
    if request.expires_ms.is_some_and(|expires| expires <= log.now) {
        sqlx::query("UPDATE ledger_requests SET state='expired',updated_ms=? WHERE id=?")
            .bind(log.now)
            .bind(request.id.to_string())
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        let system = Log {
            actor: LedgerActor::System,
            channel: LedgerChannel::System,
            ..*log
        };
        let id = request.id.to_string();
        let conversation = request.conversation_id.to_string();
        system
            .append(
                c,
                &conversation,
                "request",
                &id,
                request.revision,
                "request.expired",
            )
            .await?;
        return stale("request_expired");
    }
    Ok((V::Accepted, None))
}

/// The continuation the request's applied answer created, if any.
async fn applied_continuation(
    c: &mut Conn,
    owner: &str,
    request: &LedgerRequest,
) -> Result<Option<ContinuationRef>> {
    let row = sqlx::query("SELECT k.* FROM ledger_continuations k JOIN ledger_requests q ON q.answer_response_id=k.response_id WHERE q.id=? AND q.owner_id=? AND k.owner_id=?")
        .bind(request.id.to_string()).bind(owner).bind(owner)
        .fetch_optional(c).await.map_err(unavailable)?;
    row.map(|row| continuation(&row).map(|k| ref_of_continuation(&k)))
        .transpose()
}

/// After an accepted answer: nothing for a closed task; the other open
/// blockers' refs while any remain; the task's open continuation when it
/// already has one; else a new one for the next eligibility epoch (held
/// while the task is paused). A thread-scoped request continues the thread.
async fn continue_after(
    c: &mut Conn,
    log: &Log<'_>,
    request: &LedgerRequest,
    task: Option<&LedgerTask>,
    response: Uuid,
    carrier: Option<Uuid>,
) -> Result<(Option<ContinuationRef>, Vec<String>)> {
    let (purpose, dedupe_key, held) = match task {
        None => (
            ContinuationPurpose::ReplanThread,
            format!("request:{}:rev:{}", request.id, request.revision),
            false,
        ),
        Some(task) => {
            if task.lifecycle.is_closed() {
                return Ok((None, Vec::new()));
            }
            let remaining = blockers(c, log.owner, task.id, Some(request.id)).await?;
            if !remaining.is_empty() {
                return Ok((None, remaining));
            }
            let open = sqlx::query("SELECT * FROM ledger_continuations WHERE task_id=? AND owner_id=? AND state IN ('pending','queued','held') ORDER BY created_ms LIMIT 1")
                .bind(task.id.to_string()).bind(log.owner)
                .fetch_optional(&mut *c).await.map_err(unavailable)?;
            if let Some(open) = open {
                return Ok((Some(ref_of_continuation(&continuation(&open)?)), Vec::new()));
            }
            let epoch: i64 = sqlx::query_scalar("UPDATE ledger_tasks SET eligibility_epoch=eligibility_epoch+1 WHERE id=? RETURNING eligibility_epoch")
                .bind(task.id.to_string())
                .fetch_one(&mut *c).await.map_err(unavailable)?;
            (
                ContinuationPurpose::ContinueTaskStep,
                format!("task:{}:epoch:{epoch}", task.id),
                task.control == TaskControl::Paused,
            )
        }
    };
    let (state, hold, message) = match (held, carrier) {
        (true, _) => (
            ContinuationState::Held,
            Some(ContinuationHold::Paused),
            None,
        ),
        (false, Some(message)) => (ContinuationState::Carried, None, Some(message)),
        (false, None) => (ContinuationState::Pending, None, None),
    };
    let id = Uuid::new_v4().to_string();
    let conversation = request.conversation_id.to_string();
    let inserted = sqlx::query("INSERT OR IGNORE INTO ledger_continuations(id,owner_id,conversation_id,task_id,request_id,response_id,purpose,dedupe_key,state,hold,message_id,created_ms,updated_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&id).bind(log.owner).bind(&conversation).bind(task.map(|t| t.id.to_string()))
        .bind(request.id.to_string()).bind(response.to_string()).bind(purpose.as_str()).bind(&dedupe_key)
        .bind(state.as_str()).bind(hold.map(|h| h.as_str())).bind(message.map(|m| m.to_string()))
        .bind(log.now).bind(log.now)
        .execute(&mut *c).await.map_err(unavailable)?
        .rows_affected();
    if inserted == 1 {
        log.append(
            c,
            &conversation,
            "continuation",
            &id,
            0,
            "continuation.created",
        )
        .await?;
    }
    let row = sqlx::query("SELECT * FROM ledger_continuations WHERE owner_id=? AND dedupe_key=?")
        .bind(log.owner)
        .bind(&dedupe_key)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    Ok((Some(ref_of_continuation(&continuation(&row)?)), Vec::new()))
}
