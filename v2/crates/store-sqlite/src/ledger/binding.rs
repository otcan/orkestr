//! Binding the owner's own replies to ledger requests (ORK-888,
//! docs/v2/task-ledger-architecture.md 4.2 and 15.1). WhatsApp messages reach
//! Core through the unchanged adapter path; this internal pass reads what was
//! admitted and records which request, if any, each owner message answers.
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
//! choice; and for an approval only `R-<n> approve` / `R-<n> decline`, applied
//! to the request's current action digest and only while the revision the
//! owner saw is still current. Anything else is linked `ambiguous` for the
//! agent to clarify.
//!
//! An answer is applied as the owner's `request.respond` with the message as
//! its source: the owner's own message carries the continuation (`carried`)
//! and the ledger never queues a second turn.
//!
//! Restart safety: each message is handled in one `BEGIN IMMEDIATE`
//! transaction that writes its `ledger_message_links` row together with any
//! response, so a message is considered exactly once; a crash before commit
//! leaves it for the next pass.
use super::binding_text::{
    after_leading_ref, approval_decision, body, chosen, request_numbers, REFS_MAX,
};
use super::rows::load_request;
use super::*;
use orkestr_v2_contracts::ReplyTo;
use sqlx::Connection;

/// Owner-authored messages of enrolled conversations, accepted after the
/// enrollment, not yet considered; oldest first.
const CANDIDATES: &str = "SELECT m.id,m.owner_id,m.conversation_id FROM ledger_enrollments n
 JOIN messages m ON m.owner_id=n.owner_id AND m.conversation_id=n.conversation_id AND m.actor_kind='owner'
 JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
 JOIN events e ON e.message_id=m.id AND e.kind='message_accepted'
 WHERE CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER)>n.enrolled_ms
 AND NOT EXISTS(SELECT 1 FROM ledger_message_links l WHERE l.owner_id=m.owner_id AND l.message_id=m.id)
 ORDER BY e.occurred_at,m.sequence,m.id LIMIT ?";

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

impl Store {
    /// Bind up to `limit` not yet considered owner messages of enrolled
    /// conversations to the requests they answer (internal background pass;
    /// it acts only on the owner's own messages under the owner's rules).
    /// Returns how many messages it considered.
    pub async fn ledger_bind_owner_messages(&self, limit: u32) -> Result<u32> {
        if self.authority.is_some() {
            return Err(ResourceError::Unauthorized);
        }
        let limit = limit.min(LEDGER_PAGE_MAX);
        if limit == 0 {
            return Ok(0);
        }
        let rows: Vec<(String, String, String)> = sqlx::query_as(CANDIDATES)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(unavailable)?;
        let mut considered = 0;
        for (message, owner, conversation) in rows {
            let candidate = Candidate {
                message: Uuid::parse_str(&message).map_err(unavailable)?,
                owner,
                conversation,
            };
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(unavailable)?;
            let done = consider(&mut tx, &candidate).await?;
            tx.commit().await.map_err(unavailable)?;
            considered += u32::from(done);
        }
        Ok(considered)
    }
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
    // A revision notice is Core's wording around an edit, not a new answer.
    let notice: i64 =
        sqlx::query_scalar("SELECT count(*) FROM message_revisions WHERE notice_message_id=?")
            .bind(&id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
    if notice != 0 {
        return Ok(Link::unbound(MessageBinding::None, None));
    }
    let reply: Option<String> =
        sqlx::query_scalar("SELECT reply_to FROM message_reply_to WHERE message_id=?")
            .bind(&id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
    // Only the assistant's own reply can carry a request card; a quote of
    // anyone else's message names nothing.
    let quote = reply
        .and_then(|reply| serde_json::from_str::<ReplyTo>(&reply).ok())
        .filter(|quote| quote.is_own_reply && !quote.unavailable)
        .map(|quote| quote.text)
        .unwrap_or_default();
    let body = body(&found.text);
    let mut refs: Vec<(i64, bool)> = request_numbers(&quote)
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
        if let Some((request, revision)) =
            resolve(tx, owner, conversation, number, accepted).await?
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
    let answer = after_leading_ref(body, named.number);
    let value = match request.kind {
        // The current digest: a revised action after the owner wrote is a
        // revised request, so the answer to the old revision is stale.
        RequestKind::Approval => approval_decision(body, named.number)
            .zip(request.action.as_ref())
            .map(|(decision, action)| ResponseValue::Approval {
                decision,
                action_digest: action.digest.clone(),
                note: None,
            }),
        RequestKind::Choice => chosen(answer, &request.options)
            .map(|option| ResponseValue::Choice { option, note: None }),
        _ => Some(answer.trim())
            .filter(|text| valid_ledger_text(text, LEDGER_TEXT_MAX))
            .map(|text| ResponseValue::Text { text: text.into() }),
    };
    let Some(value) = value else {
        return Ok(Link::unbound(
            MessageBinding::Ambiguous,
            Some(named.request),
        ));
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

/// Request `R-number` of this conversation with its revision when the
/// message was accepted. `None` for another conversation's request and for
/// one opened only after the message.
async fn resolve(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    conversation: &str,
    number: i64,
    accepted: i64,
) -> Result<Option<(Uuid, i64)>> {
    let row: Option<(String, Option<i64>)> = sqlx::query_as("SELECT q.id,(SELECT max(v.entity_revision) FROM ledger_events v WHERE v.owner_id=q.owner_id AND v.entity='request' AND v.entity_id=q.id AND v.event IN ('request.opened','request.revised') AND v.occurred_ms<?) FROM ledger_requests q WHERE q.owner_id=? AND q.conversation_id=? AND q.number=?")
        .bind(accepted).bind(owner).bind(conversation).bind(number)
        .fetch_optional(&mut **tx).await.map_err(unavailable)?;
    match row {
        Some((id, Some(revision))) => {
            Ok(Some((Uuid::parse_str(&id).map_err(unavailable)?, revision)))
        }
        _ => Ok(None),
    }
}
