//! `request.respond` (owner) and `request.bind_message` (agent binding a
//! verified owner message), and the continuation an accepted answer creates.
//!
//! Every well-formed answer is kept as a response row, also when it is not
//! applied (duplicate, conflict, stale); only `accepted` changes the request.
//! An accepted answer makes the task eligible again once no other blocking
//! request remains: one continuation per eligibility epoch, carried by the
//! owner's own message when there is one, otherwise pending (web).
use super::bind::{bind_checks, Recorder};
use super::binding::bound_answer;
use super::command::{blockers, Ctx};
use super::rows::{
    continuation, load_request, load_task, ref_of_continuation, ref_of_request, ref_of_task,
};
use super::*;

pub(super) struct Answer<'a> {
    pub request: LedgerRequestId,
    pub expected_revision: i64,
    pub value: &'a ResponseValue,
    pub source: Option<&'a QuestionAnchor>,
    /// `request.bind_message`: the owner's message the agent binds.
    pub bound_message: Option<Uuid>,
}

/// Largest stored response value (the column's CHECK).
const VALUE_MAX: usize = 8_192;

pub(super) fn refuses_action(words: &str) -> bool {
    let words = words.trim().trim_end_matches(['.', '!']);
    [
        "no",
        "decline",
        "no thanks",
        "do not proceed",
        "don't proceed",
    ]
    .iter()
    .any(|refusal| words.eq_ignore_ascii_case(refusal))
}

pub(super) async fn respond(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    answer: Answer<'_>,
) -> Result<LedgerReceipt> {
    let request = load_request(c, &ctx.owner, answer.request.0).await?;
    let conversation = request.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    let browser_answer = matches!(
        ctx.caller,
        Caller::Owner {
            channel: LedgerChannel::Web,
            source_message: None,
            ..
        }
    );
    if (answer.source.is_some() || request.requires_historical_question_anchor()) && !browser_answer
    {
        return Err(ResourceError::Unauthorized);
    }
    let canonical = if browser_answer {
        super::request_source::source(c, &request, &ctx.owner).await?
    } else {
        None
    };
    let source_required = answer.source.is_some()
        || request.requires_historical_question_anchor()
        || canonical
            .as_ref()
            .is_some_and(|source| source.reference.kind != RequestSourceKind::Result);
    if source_required
        && !super::request::source_matches(c, &ctx.owner, &request, answer.source).await?
    {
        return Err(ResourceError::Conflict(
            "ledger_request_response_source_unverified",
        ));
    }
    let goal_decision = super::goals::verify_answer_route(c, ctx, &request).await?;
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
                value: None,
            },
        ),
        (Caller::Agent { .. }, Some(message)) => {
            let recorder = bind_checks(c, ctx, &request, message, answer.value).await?;
            // The reply binder already answered this request with this
            // message: the agent's binding is that answer, not a new one.
            if let Some(response) = bound_answer(c, &ctx.owner, message, request.id).await? {
                let mut receipt = ctx.receipt("request.bind_message");
                receipt.duplicate = true;
                receipt.note = Some("already_bound".into());
                receipt.response = Some(response);
                receipt.continuation = applied_continuation(c, &ctx.owner, &request).await?;
                if let Some(task) = request.task_id {
                    ctx.link(c, task).await?;
                    receipt.task = Some(ref_of_task(&load_task(c, &ctx.owner, task.0).await?));
                }
                receipt.request = Some(ref_of_request(&request));
                return Ok(receipt);
            }
            ("request.bind_message", recorder)
        }
        _ => return Err(ResourceError::Invalid),
    };
    let continuous_decision = request
        .request_key
        .starts_with(CONTINUOUS_NO_PROGRESS_REQUEST);
    let direction_answer =
        continuous_decision && matches!(answer.value, ResponseValue::Text { .. });
    if !answer.value.fits(request.kind) && !direction_answer {
        return Err(ResourceError::Invalid);
    }
    if let ResponseValue::Choice { option, .. } = answer.value {
        if !request.options.iter().any(|o| &o.key == option) {
            return Err(ResourceError::Invalid);
        }
    }
    // A bound text answer is the owner's own words, never the agent's.
    let answer = Answer {
        value: recorder.value.as_ref().unwrap_or(answer.value),
        ..answer
    };
    if continuous_decision
        && matches!(answer.value, ResponseValue::Text { text } if ["continue", "yes", "approve"]
            .iter().any(|word| text.trim().trim_end_matches(['.', '!']).eq_ignore_ascii_case(word)))
    {
        return Err(ResourceError::Conflict(
            "continuous_exact_approval_required",
        ));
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
            let declined = direction_answer
                || matches!(
                    answer.value,
                    ResponseValue::Approval {
                        decision: ApprovalDecision::Decline,
                        ..
                    }
                )
                || (goal_decision
                    && matches!(answer.value, ResponseValue::Choice { option, .. } if option == "decline"));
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
            let event = if request.asked_by_coordinator {
                "request.responded".to_owned()
            } else {
                format!("request.{}", state.as_str())
            };
            log.append(
                c,
                &conversation,
                "request",
                &request.id.to_string(),
                request.revision,
                &event,
            )
            .await?;
            let refused = continuous_decision
                && match answer.value {
                    ResponseValue::Text { text } => refuses_action(text),
                    ResponseValue::Approval {
                        decision: ApprovalDecision::Decline,
                        note,
                        ..
                    } => note.is_none(),
                    _ => false,
                };
            let (continuation, remaining) = if goal_decision {
                super::goals::apply_answer(c, ctx, &request, declined).await?;
                (None, Vec::new())
            } else if refused {
                (None, Vec::new())
            } else {
                continue_after(
                    c,
                    &log,
                    &request,
                    task.as_ref(),
                    response_id,
                    recorder.source_message,
                    &mut receipt.note,
                )
                .await?
            };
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
    note: &mut Option<String>,
) -> Result<(Option<ContinuationRef>, Vec<String>)> {
    if request.asked_by_coordinator {
        // The owner message remains an ordinary input. Web card answers
        // are available through the answer feed without scheduling a run.
        return Ok((None, Vec::new()));
    }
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
            if request.requires_historical_question_anchor() {
                if let Some(wait) =
                    super::request_adoption::continuation_wait(c, log.owner, task).await?
                {
                    *note = Some(wait.into());
                    return Ok((None, Vec::new()));
                }
            }
            // Reuse only a continuation nothing has taken over yet (pending
            // or held). The owner's own message takes a pending one over:
            // his turn carries it. Queued, carried or started ones are in
            // the runtime's hands: the next epoch gets its own.
            let open = sqlx::query("SELECT * FROM ledger_continuations WHERE task_id=? AND owner_id=? AND state IN ('pending','held') ORDER BY created_ms LIMIT 1")
                .bind(task.id.to_string()).bind(log.owner)
                .fetch_optional(&mut *c).await.map_err(unavailable)?;
            if let Some(open) = open {
                let mut open = continuation(&open)?;
                if let (ContinuationState::Pending, Some(message)) = (open.state, carrier) {
                    sqlx::query("UPDATE ledger_continuations SET state='carried',message_id=?,updated_ms=? WHERE id=?")
                        .bind(message.to_string()).bind(log.now).bind(open.id.to_string())
                        .execute(&mut *c).await.map_err(unavailable)?;
                    let id = open.id.to_string();
                    let conversation = request.conversation_id.to_string();
                    log.append(
                        c,
                        &conversation,
                        "continuation",
                        &id,
                        0,
                        "continuation.carried",
                    )
                    .await?;
                    open.state = ContinuationState::Carried;
                    open.message_id = Some(message);
                }
                // A newer answer in the owner's own message carries what a
                // held one could not: its notice no longer applies.
                if open.state == ContinuationState::Held && carrier.is_some() {
                    let (conversation, id) =
                        (request.conversation_id.to_string(), open.id.to_string());
                    super::answer_notice::close_answer_notice(c, log, &conversation, &id).await?;
                }
                return Ok((Some(ref_of_continuation(&open)), Vec::new()));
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
