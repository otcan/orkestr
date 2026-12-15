//! Binding the owner's own replies to ledger requests (ORK-888,
//! docs/v2/task-ledger-architecture.md 4.2 and 15). This pass reads messages
//! admitted through the ordinary input path and records which request, if
//! any, each owner message answers.
//!
//! Authority: the verified owner's input and edits must come from the
//! WhatsApp adapter's service credential. Members, V1 owner relays,
//! external senders, relayed agents and the connected assistant
//! (`v1_agent`) are never considered. A reference (`R-n` in the owner's own
//! words, or in the quoted text of the assistant's own reply) resolves only to
//! a request of the message's own conversation that existed when the message
//! was accepted, at the revision current then. Several requests are ambiguous
//! and nothing is guessed. Only exact forms bind (`binding_text.rs`): text
//! for information, review, access and direction; one exact option for a
//! choice; and an explicit `R-<n> approve` / `R-<n> decline` in the
//! owner's own words for approvals. A WhatsApp footer's delivery evidence
//! can also supply a compact reference, with exact yes/no for approvals.
//! Both forms apply to the current digest only while the revision the
//! owner saw remains current.
//!
//! Edits and removals: a message edited or deleted before the binder saw it
//! answers nothing; an edit answers through its notice with the corrected
//! words. Corrections to explicit R-n answers use the existing duplicate or
//! conflict rules. Compact footer answers require a still-open request.
//!
//! An answer is applied as the owner's `request.respond` with the message as
//! its source: the owner's own message carries the continuation (`carried`)
//! and the ledger never queues a second turn.
//!
//! Restart safety: each message is handled in one `BEGIN IMMEDIATE`
//! transaction that writes its `ledger_message_links` row and the binder's
//! read position together with any response, so a message is considered
//! exactly once; a crash before commit leaves it for the next pass
//! (`binding_pass.rs` drives the pass).
use super::binding_text::{
    after_leading_ref, approval_decision, body, chosen, owner_words, request_numbers,
    unclipped_quote, REFS_MAX,
};
use super::rows::load_request;
use super::*;
use crate::intake::ReplyContext;
use sqlx::Connection;

/// One owner message to consider.
pub(super) struct Candidate {
    pub message: Uuid,
    pub owner: String,
    pub conversation: String,
}

/// What considering one message concluded.
struct Link {
    binding: MessageBinding,
    request: Option<Uuid>,
    response: Option<Uuid>,
}
impl Link {
    fn unbound(binding: MessageBinding, request: Option<Uuid>) -> Self {
        Self {
            binding,
            request,
            response: None,
        }
    }
}

/// A reference resolved to a request of the message's conversation.
#[derive(Clone, Copy)]
struct Named {
    number: i64,
    request: Uuid,
    /// The request's revision when the message was accepted.
    revision: i64,
    /// Named by the quoted own reply (else by the owner's own words).
    quoted: bool,
}

/// Consider one message inside the caller's transaction: its link row and any
/// response are written together. `false`: nothing to do (already linked, no
/// longer enrolled, or accepted before the enrollment).
pub(super) async fn consider(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
) -> Result<bool> {
    let Candidate {
        message,
        owner,
        conversation,
    } = candidate;
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_message_links WHERE owner_id=? AND message_id=?",
    )
    .bind(owner)
    .bind(message.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if linked != 0 {
        return Ok(false);
    }
    let participating = enrollment::PARTICIPATING;
    let enrolled_ms: Option<i64> = sqlx::query_scalar(&format!(
        "SELECT n.enrolled_ms FROM ledger_enrollments n
         JOIN messages m ON m.id=? AND m.owner_id=n.owner_id AND m.conversation_id=n.conversation_id
         WHERE n.owner_id=? AND n.conversation_id=? AND {participating}
         AND m.sequence>coalesce((SELECT p.binding_floor FROM ledger_enrollment_policy p
                                  WHERE p.owner_id=n.owner_id AND p.conversation_id=n.conversation_id),0)",
    ))
    .bind(message.to_string())
    .bind(owner)
    .bind(conversation)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some(enrolled_ms) = enrolled_ms else {
        return Ok(false);
    };
    let found = match owner_message(tx, owner, conversation, *message).await {
        Ok(found) => found,
        Err(ResourceError::Conflict(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let Some(accepted) = found.accepted_ms.filter(|accepted| *accepted > enrolled_ms) else {
        return Ok(false);
    };
    let input = match binding_input(tx, owner, conversation, *message, found).await {
        Ok(input) => input,
        Err(ResourceError::Conflict(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    // The adapter's task command route consumes these sources. The binder
    // can reach the message first, including when it quotes a request.
    if input.as_ref().is_some_and(|input| {
        super::whatsapp_binding::task_command(binding_text::body(&input.text)).is_some()
    }) {
        return Ok(false);
    }
    let link = decide(tx, candidate, input.as_ref(), accepted).await?;
    sqlx::query("INSERT INTO ledger_message_links(owner_id,message_id,conversation_id,binding,request_id,response_id,considered_ms) VALUES(?,?,?,?,?,?,?)")
        .bind(owner).bind(message.to_string()).bind(conversation).bind(link.binding.as_str())
        .bind(link.request.map(|r| r.to_string())).bind(link.response.map(|r| r.to_string())).bind(now_ms())
        .execute(&mut **tx).await.map_err(unavailable)?;
    Ok(true)
}

async fn decide(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    input: Option<&OwnerInput>,
    accepted: i64,
) -> Result<Link> {
    let Candidate {
        message,
        owner,
        conversation,
    } = candidate;
    let id = message.to_string();
    // The agent already bound this message (`request.bind_message`).
    let bound: Option<(String, String, Option<String>)> = sqlx::query_as("SELECT id,request_id,binding FROM ledger_responses WHERE owner_id=? AND source_message_id=? ORDER BY created_ms,id LIMIT 1")
        .bind(owner).bind(&id)
        .fetch_optional(&mut **tx).await.map_err(unavailable)?;
    if let Some((response, request, binding)) = bound {
        return Ok(Link {
            binding: binding
                .as_deref()
                .and_then(MessageBinding::parse)
                .unwrap_or(MessageBinding::AgentProposed),
            request: Some(Uuid::parse_str(&request).map_err(unavailable)?),
            response: Some(Uuid::parse_str(&response).map_err(unavailable)?),
        });
    }
    let Some(input) = input else {
        return Ok(Link::unbound(MessageBinding::None, None));
    };
    if input.channel == LedgerChannel::Web {
        let Some((number, revision, operation, words)) = super::binding_web::form(&input.text)
        else {
            return Ok(Link::unbound(MessageBinding::None, None));
        };
        let Some((request_id, seen_revision)) =
            resolve(tx, owner, conversation, number, accepted, accepted).await?
        else {
            return Ok(Link::unbound(MessageBinding::None, None));
        };
        let request = load_request(tx, owner, request_id).await?;
        if seen_revision != revision || request.revision != revision {
            return Ok(Link::unbound(MessageBinding::Ambiguous, Some(request_id)));
        }
        let Some(value) = super::binding_web::value(&request, operation, words) else {
            return Ok(Link::unbound(MessageBinding::Ambiguous, Some(request_id)));
        };
        return apply_channel(
            tx,
            candidate,
            Named {
                number,
                request: request_id,
                revision,
                quoted: false,
            },
            value,
            LedgerChannel::Web,
        )
        .await;
    }
    if let Some(ReplyContext::Whatsapp { whatsapp, .. }) = &input.context {
        return numbered(tx, candidate, input, accepted, whatsapp).await;
    }
    // Only the assistant's own reply can carry a request card.
    let quote = input
        .context
        .as_ref()
        .and_then(ReplyContext::quote_ref)
        .filter(|quote| quote.is_own_reply && !quote.unavailable);
    // A card answered through its quote is answered as it was when sent.
    let card_ms = match quote.and_then(|quote| quote.sent_at.as_deref()) {
        Some(sent) => card_time(tx, sent).await?,
        None => None,
    };
    let quoted = quote.map_or("", |quote| unclipped_quote(&quote.text));
    let body = body(&input.text);
    let mut refs: Vec<(i64, bool)> = request_numbers(quoted)
        .into_iter()
        .map(|n| (n, true))
        .collect();
    for number in request_numbers(body) {
        if !refs.iter().any(|(n, _)| *n == number) {
            refs.push((number, false));
        }
    }
    if refs.len() > REFS_MAX {
        return Ok(Link::unbound(MessageBinding::Ambiguous, None));
    }
    let mut named = Vec::new();
    for (number, quoted) in refs {
        let at = match card_ms {
            Some(card) if quoted => card.min(accepted),
            _ => accepted,
        };
        if let Some((request, revision)) =
            resolve(tx, owner, conversation, number, at, accepted).await?
        {
            named.push(Named {
                number,
                request,
                revision,
                quoted,
            });
        }
    }
    let [named] = named[..] else {
        let binding = if named.is_empty() {
            MessageBinding::None
        } else {
            MessageBinding::Ambiguous
        };
        return Ok(Link::unbound(binding, None));
    };
    let request = load_request(tx, owner, named.request).await?;
    let value = match request.kind {
        // Only the owner's own words name an approved request: a quote never
        // supplies the reference of a decision. The digest is the current
        // one; a revised action after the owner wrote is a revised request,
        // so the answer to the old revision is stale.
        RequestKind::Approval if request_numbers(body) == [named.number] => {
            approval_decision(body, named.number)
                .zip(request.action.as_ref())
                .map(|(decision, action)| ResponseValue::Approval {
                    decision,
                    action_digest: action.digest.clone(),
                    note: None,
                })
                .or_else(|| {
                    if request
                        .request_key
                        .starts_with(CONTINUOUS_NO_PROGRESS_REQUEST)
                    {
                        super::binding_web::explicit_text(after_leading_ref(body, named.number))
                    } else {
                        None
                    }
                })
        }
        RequestKind::Approval => None,
        RequestKind::Choice => chosen(after_leading_ref(body, named.number), &request.options)
            .map(|option| ResponseValue::Choice { option, note: None }),
        _ => {
            if super::request_source::source(tx, &request, owner)
                .await?
                .is_some()
            {
                // Thread-native questions distinguish a discussion from an
                // explicit answer. Naming/quoting a request alone is context.
                super::binding_web::form(body)
                    .filter(|(number, revision, _, _)| {
                        *number == named.number && *revision == named.revision
                    })
                    .and_then(|(_, _, operation, words)| {
                        super::binding_web::value(&request, operation, words)
                    })
                    .or_else(|| {
                        super::binding_web::explicit_text(after_leading_ref(body, named.number))
                    })
            } else {
                owner_words(&input.text, Some(named.number))
                    .map(|text| ResponseValue::Text { text })
            }
        }
    };
    let Some(value) = value else {
        return Ok(Link::unbound(
            MessageBinding::Ambiguous,
            Some(named.request),
        ));
    };
    apply(tx, candidate, named, value).await
}

/// Resolve the adapter's frozen footer evidence through the same owner path.
async fn numbered(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    input: &OwnerInput,
    accepted: i64,
    evidence: &WhatsappLedgerReply,
) -> Result<Link> {
    use super::whatsapp_binding::{form, value};
    let words = if input.edit_notice.is_some() {
        body(&input.text)
    } else {
        &evidence.text
    };
    let Some((item, answer)) = form(evidence, words) else {
        return Ok(Link::unbound(MessageBinding::None, None));
    };
    let Some((id, revision)) = resolve(
        tx,
        &candidate.owner,
        &candidate.conversation,
        item.number,
        accepted,
        accepted,
    )
    .await?
    else {
        return Ok(Link::unbound(MessageBinding::None, None));
    };
    let request = load_request(tx, &candidate.owner, id).await?;
    if request.state != RequestState::Open
        || revision != item.revision
        || request.revision != revision
        || request
            .expires_ms
            .is_some_and(|expires| expires <= now_ms())
        || !super::whatsapp::answerable(&request)
    {
        return Ok(Link::unbound(MessageBinding::None, None));
    }
    let value = if request.kind == RequestKind::Information
        && super::request_source::source(tx, &request, &candidate.owner)
            .await?
            .is_some()
    {
        super::binding_web::explicit_text(answer)
    } else {
        value(&request, answer)
    };
    let Some(value) = value else {
        return Ok(Link::unbound(MessageBinding::Ambiguous, Some(id)));
    };
    if !super::whatsapp_turn::fits(
        input.edit_notice.as_deref().unwrap_or(&input.text),
        item.number,
    ) {
        return Ok(Link::unbound(MessageBinding::None, None));
    }
    let named = Named {
        number: item.number,
        request: id,
        revision,
        quoted: evidence.quoted,
    };
    apply(tx, candidate, named, value).await
}

/// Record the answer as the owner's `request.respond` from this message,
/// inside a savepoint: a refused command leaves only the link behind.
async fn apply(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    named: Named,
    value: ResponseValue,
) -> Result<Link> {
    apply_channel(tx, candidate, named, value, LedgerChannel::Whatsapp).await
}

async fn apply_channel(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    named: Named,
    value: ResponseValue,
    channel: LedgerChannel,
) -> Result<Link> {
    let binding = if named.quoted {
        MessageBinding::ReplyQuote
    } else {
        MessageBinding::ExplicitRef
    };
    let caller = Caller::Owner {
        owner: OwnerId(Uuid::parse_str(&candidate.owner).map_err(unavailable)?),
        channel,
        source_message: Some(candidate.message),
        binding: Some(binding),
    };
    let envelope = LedgerCommandEnvelope {
        command_id: format!("bind:{}", named.request),
        command: LedgerCommand::RequestRespond(RequestRespond {
            request_id: LedgerRequestId(named.request),
            expected_request_revision: named.revision,
            response: value,
            source: None,
        }),
    };
    let mut savepoint = Connection::begin(&mut **tx).await.map_err(unavailable)?;
    match ledger_apply(&mut savepoint, &caller, &envelope).await {
        Ok(receipt) => {
            savepoint.commit().await.map_err(unavailable)?;
            Ok(Link {
                binding,
                request: Some(named.request),
                response: receipt.response.map(|response| response.id.0),
            })
        }
        Err(ResourceError::Unavailable) => Err(ResourceError::Unavailable),
        Err(_) => {
            savepoint.rollback().await.map_err(unavailable)?;
            Ok(Link::unbound(
                MessageBinding::Ambiguous,
                Some(named.request),
            ))
        }
    }
}

/// Request `R-number` of this conversation with its revision at `at` (when
/// the owner saw it). `None` for another conversation's request and for one
/// opened only after the message. A card time before the request existed is
/// a clock difference, not an earlier request: the revision at acceptance.
async fn resolve(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    conversation: &str,
    number: i64,
    at: i64,
    accepted: i64,
) -> Result<Option<(Uuid, i64)>> {
    const REVISION: &str = "SELECT max(v.entity_revision) FROM ledger_events v WHERE v.owner_id=q.owner_id AND v.entity='request' AND v.entity_id=q.id AND v.event IN ('request.opened','request.revised') AND v.occurred_ms<";
    let row: Option<(String, Option<i64>)> = sqlx::query_as(&format!("SELECT q.id,coalesce(({REVISION}?1),({REVISION}?2)) FROM ledger_requests q WHERE q.owner_id=?3 AND q.conversation_id=?4 AND q.number=?5"))
        .bind(at).bind(accepted).bind(owner).bind(conversation).bind(number)
        .fetch_optional(&mut **tx).await.map_err(unavailable)?;
    match row {
        Some((id, Some(revision))) => {
            Ok(Some((Uuid::parse_str(&id).map_err(unavailable)?, revision)))
        }
        _ => Ok(None),
    }
}

/// When a quoted card was sent (UTC ms), from the relay's ISO timestamp; a
/// time in whole seconds covers the rest of its second.
async fn card_time(tx: &mut Transaction<'_, Sqlite>, sent: &str) -> Result<Option<i64>> {
    let at: Option<i64> =
        sqlx::query_scalar("SELECT CAST(ROUND(unixepoch(?,'subsec')*1000) AS INTEGER)")
            .bind(sent)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
    Ok(at.map(|at| if sent.contains('.') { at } else { at + 999 }))
}

/// The reply binder's own answer to `request` from `message`, if it recorded
/// one (an agent binding the same message gets it back as a duplicate).
pub(super) async fn bound_answer(
    c: &mut Conn,
    owner: &str,
    message: Uuid,
    request: LedgerRequestId,
) -> Result<Option<ResponseRef>> {
    let row: Option<(String, String)> = sqlx::query_as("SELECT r.id,r.validation FROM ledger_message_links l JOIN ledger_responses r ON r.id=l.response_id AND r.owner_id=l.owner_id WHERE l.owner_id=? AND l.message_id=? AND l.request_id=?")
        .bind(owner).bind(message.to_string()).bind(request.to_string())
        .fetch_optional(c).await.map_err(unavailable)?;
    row.map(|(id, validation)| {
        Ok(ResponseRef {
            id: LedgerResponseId(Uuid::parse_str(&id).map_err(unavailable)?),
            validation: ResponseValidation::parse(&validation).ok_or(ResourceError::Unavailable)?,
        })
    })
    .transpose()
}
