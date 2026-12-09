//! Binding the owner's own replies to ledger requests (ORK-888,
//! docs/v2/task-ledger-architecture.md 4.2 and 15). This pass reads messages
//! admitted through the ordinary input path and records which request, if
//! any, each owner message answers.
//!
//! Authority: only messages whose verified author is the owner
//! (`message_authors.author = 'owner'`) are ever read. Members, V1 owner
//! relays, external senders, relayed agents and the connected assistant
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
    // The same owner-message verification every ledger command uses.
    let found = match owner_message(tx, owner, conversation, *message).await {
        Ok(found) => found,
        Err(ResourceError::Conflict(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let enrolled_ms: Option<i64> = sqlx::query_scalar(
        "SELECT enrolled_ms FROM ledger_enrollments WHERE owner_id=? AND conversation_id=?",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some(accepted) = found
        .accepted_ms
        .filter(|accepted| enrolled_ms.is_some_and(|enrolled| *accepted > enrolled))
    else {
        return Ok(false);
    };
    let link = decide(tx, candidate, &found, accepted).await?;
    sqlx::query("INSERT INTO ledger_message_links(owner_id,message_id,conversation_id,binding,request_id,response_id,considered_ms) VALUES(?,?,?,?,?,?,?)")
        .bind(owner).bind(message.to_string()).bind(conversation).bind(link.binding.as_str())
        .bind(link.request.map(|r| r.to_string())).bind(link.response.map(|r| r.to_string())).bind(now_ms())
        .execute(&mut **tx).await.map_err(unavailable)?;
    Ok(true)
}

async fn decide(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    found: &OwnerMessage,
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
    // Edited or deleted before the binder saw it: the original answers
    // nothing; an edit answers through its own notice message.
    let revised: i64 =
        sqlx::query_scalar("SELECT count(*) FROM message_revisions WHERE target_message_id=?")
            .bind(&id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
    if revised != 0 {
        return Ok(Link::unbound(MessageBinding::None, None));
    }
    // A revision notice: an edit counts as the owner's message with the
    // corrected words (quoting what the original quoted) unless a later
    // revision replaced it; a removal answers nothing.
    let notice: Option<(String, String, Option<String>, bool)> = sqlx::query_as("SELECT v.target_message_id,v.kind,v.text,EXISTS(SELECT 1 FROM message_revisions w WHERE w.target_message_id=v.target_message_id AND w.revision>v.revision) FROM message_revisions v WHERE v.notice_message_id=?")
        .bind(&id)
        .fetch_optional(&mut **tx).await.map_err(unavailable)?;
    let edited = notice.is_some();
    let (words, quoting) = match notice {
        None => (found.text.clone(), id.clone()),
        Some((target, kind, Some(text), false)) if kind == "edit" => (text, target),
        Some(_) => return Ok(Link::unbound(MessageBinding::None, None)),
    };
    let context = reply_context(tx, &quoting).await?;
    if let Some(ReplyContext::Whatsapp { whatsapp, .. }) = &context {
        return numbered(
            tx,
            candidate,
            found,
            accepted,
            whatsapp,
            edited.then_some(words.as_str()),
        )
        .await;
    }
    // Only the assistant's own reply can carry a request card.
    let quote = context
        .and_then(ReplyContext::quote)
        .filter(|quote| quote.is_own_reply && !quote.unavailable);
    // A card answered through its quote is answered as it was when sent.
    let card_ms = match quote.as_ref().and_then(|quote| quote.sent_at.as_deref()) {
        Some(sent) => card_time(tx, sent).await?,
        None => None,
    };
    let quoted = quote
        .as_ref()
        .map_or("", |quote| unclipped_quote(&quote.text));
    let body = body(&words);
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
        }
        RequestKind::Approval => None,
        RequestKind::Choice => chosen(after_leading_ref(body, named.number), &request.options)
            .map(|option| ResponseValue::Choice { option, note: None }),
        _ => owner_words(&words, Some(named.number)).map(|text| ResponseValue::Text { text }),
    };
    let Some(value) = value else {
        return Ok(Link::unbound(
            MessageBinding::Ambiguous,
            Some(named.request),
        ));
    };
    apply(tx, candidate, found, named, value).await
}

pub(super) async fn reply_context(c: &mut Conn, message: &str) -> Result<Option<ReplyContext>> {
    let json: Option<String> =
        sqlx::query_scalar("SELECT reply_to FROM message_reply_to WHERE message_id=?")
            .bind(message)
            .fetch_optional(c)
            .await
            .map_err(unavailable)?;
    Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
}

/// Resolve the adapter's frozen footer evidence through the same owner path.
async fn numbered(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    found: &OwnerMessage,
    accepted: i64,
    evidence: &WhatsappLedgerReply,
    edited_words: Option<&str>,
) -> Result<Link> {
    use super::whatsapp_binding::{form, value};
    let words = edited_words.map_or(evidence.text.as_str(), body);
    let Some((item, answer)) = form(evidence, words).filter(|_| found.machine) else {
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
    let Some(value) = value(&request, answer) else {
        return Ok(Link::unbound(MessageBinding::Ambiguous, Some(id)));
    };
    if !super::whatsapp_turn::fits(&found.text, item.number) {
        return Ok(Link::unbound(MessageBinding::None, None));
    }
    let named = Named {
        number: item.number,
        request: id,
        revision,
        quoted: evidence.quoted,
    };
    apply(tx, candidate, found, named, value).await
}

/// Record the answer as the owner's `request.respond` from this message,
/// inside a savepoint: a refused command leaves only the link behind.
async fn apply(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    found: &OwnerMessage,
    named: Named,
    value: ResponseValue,
) -> Result<Link> {
    let binding = if named.quoted {
        MessageBinding::ReplyQuote
    } else {
        MessageBinding::ExplicitRef
    };
    let caller = Caller::Owner {
        owner: OwnerId(Uuid::parse_str(&candidate.owner).map_err(unavailable)?),
        channel: if found.machine {
            LedgerChannel::Whatsapp
        } else {
            LedgerChannel::Web
        },
        source_message: Some(candidate.message),
        binding: Some(binding),
    };
    let envelope = LedgerCommandEnvelope {
        command_id: format!("bind:{}", named.request),
        command: LedgerCommand::RequestRespond(RequestRespond {
            request_id: LedgerRequestId(named.request),
            expected_request_revision: named.revision,
            response: value,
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
