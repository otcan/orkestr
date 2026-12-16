//! Natural replies use authenticated transport context and an immutable
//! question source. Text similarity and the latest open request are not scope.
use super::*;

/// Bind this new seam before intake commits. Legacy explicit forms continue
/// through the existing binder; a later natural reply first drains its prefix.
/// Return whether attention may treat this original owner input as disregard.
pub(crate) async fn on_admission(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    conversation: &str,
    message: Uuid,
) -> Result<bool> {
    let found = match owner_message(tx, owner, conversation, message).await {
        Ok(found) => found,
        Err(ResourceError::Conflict(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let Some(input) = source::task_input(tx, message, &found).await? else {
        return Ok(false);
    };
    let retired: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM owner_input_retirements WHERE message_id=?)",
    )
    .bind(message.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if retired {
        return Ok(false);
    }
    let candidate = Candidate {
        message,
        owner: owner.to_owned(),
        conversation: conversation.to_owned(),
    };
    let natural = match (&input.channel, &input.context) {
        (LedgerChannel::Web, _) => quoted_source(tx, &candidate, &input).await?,
        (LedgerChannel::Whatsapp, Some(ReplyContext::Whatsapp { whatsapp, .. })) => {
            delivered_sources(tx, &candidate, whatsapp).await?
        }
        _ => false,
    };
    if !natural {
        // Keep legacy explicit answers on their existing binder/recovery path.
        // Until that pass records the answer, do not call it an ignored ask.
        return Ok(!legacy_explicit(tx, &candidate, &input).await?);
    }
    let sequence: i64 = sqlx::query_scalar(
        "SELECT sequence FROM messages WHERE id=? AND owner_id=? AND conversation_id=?",
    )
    .bind(message.to_string())
    .bind(owner)
    .bind(conversation)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    super::super::binding_pass::bind_through(tx, owner, conversation, sequence).await?;
    let ambiguous: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_message_links
         WHERE owner_id=? AND message_id=? AND binding='ambiguous' AND response_id IS NULL)",
    )
    .bind(owner)
    .bind(message.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if ambiguous {
        // One canonical delivery intent, including replay after a lost ACK.
        // This post creates no request, owner input or execution wake.
        sqlx::query(
            "INSERT INTO conversation_posts
             (id,owner_id,conversation_id,request_key,author,label,text,after_sequence,created_ms)
             VALUES(?,?,?,?,'agent','Question clarification',?,?,?)
             ON CONFLICT(owner_id,conversation_id,request_key) DO NOTHING",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(owner)
        .bind(conversation)
        .bind(format!("ledger-reply-clarification:{message}"))
        .bind("Which current question are you answering, and what is your decision?")
        .bind(sequence)
        .bind(now_ms())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    Ok(true)
}

pub(super) async fn quoted_source(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    input: &OwnerInput,
) -> Result<bool> {
    let Some(id) = input
        .context
        .as_ref()
        .and_then(ReplyContext::quote_ref)
        .filter(|quote| quote.is_own_reply && !quote.unavailable)
        .and_then(|quote| quote.message_id.as_deref())
    else {
        return Ok(false);
    };
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_request_sources
         WHERE owner_id=? AND conversation_id=? AND source_id=?)",
    )
    .bind(&candidate.owner)
    .bind(&candidate.conversation)
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

async fn legacy_explicit(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    input: &OwnerInput,
) -> Result<bool> {
    let Some(accepted) = input.accepted_ms else {
        return Ok(false);
    };
    let words = body(&input.text);
    let form = super::super::binding_web::form(words);
    let number = match form {
        Some((number, _, _, _)) => number,
        None if input.channel == LedgerChannel::Whatsapp => {
            let numbers = request_numbers(words);
            let [number] = numbers.as_slice() else {
                return Ok(false);
            };
            *number
        }
        None => return Ok(false),
    };
    let Some((id, revision)) = resolve(
        tx,
        &candidate.owner,
        &candidate.conversation,
        number,
        accepted,
        accepted,
    )
    .await?
    else {
        return Ok(false);
    };
    let request = load_request(tx, &candidate.owner, id).await?;
    if request.revision != revision
        || request.state != RequestState::Open
        || request
            .expires_ms
            .is_some_and(|expires| expires <= now_ms())
    {
        return Ok(false);
    }
    Ok(if let Some((_, seen, operation, answer)) = form {
        seen == revision && super::super::binding_web::value(&request, operation, answer).is_some()
    } else {
        match request.kind {
            RequestKind::Approval => approval_decision(words, number).is_some(),
            RequestKind::Choice => {
                chosen(after_leading_ref(words, number), &request.options).is_some()
            }
            _ => {
                super::super::binding_web::explicit_text(after_leading_ref(words, number)).is_some()
            }
        }
    })
}

pub(super) async fn delivered_sources(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    evidence: &WhatsappLedgerReply,
) -> Result<bool> {
    for item in &evidence.items {
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ledger_request_sources s
             JOIN ledger_requests q ON q.id=s.request_id AND q.owner_id=s.owner_id
              AND q.conversation_id=s.conversation_id
             WHERE s.owner_id=? AND s.conversation_id=? AND q.number=? AND s.request_revision=?)",
        )
        .bind(&candidate.owner)
        .bind(&candidate.conversation)
        .bind(item.number)
        .bind(item.revision)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn source_current(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    request: &LedgerRequest,
    source: &RequestSource,
    accepted: i64,
) -> Result<bool> {
    let existed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_request_sources WHERE owner_id=? AND conversation_id=?
         AND request_id=? AND source_kind=? AND source_id=? AND request_revision=? AND text_sha256=? AND created_ms<=?
         AND NOT EXISTS(SELECT 1 FROM owner_input_retirements WHERE message_id=?))",
    )
    .bind(&candidate.owner)
    .bind(&candidate.conversation)
    .bind(request.id.to_string())
    .bind(source.reference.kind.as_str())
    .bind(source.reference.id.to_string())
    .bind(source.request_revision)
    .bind(&source.text_sha256)
    .bind(accepted)
    .bind(candidate.message.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if !existed {
        return Ok(false);
    }
    Ok(super::super::request_source::text(
        tx,
        &candidate.owner,
        &candidate.conversation,
        &source.reference,
    )
    .await?
    .is_some_and(|text| {
        crate::digest(&text) == source.text_sha256
            && (request.kind != RequestKind::Approval
                || request
                    .action
                    .as_ref()
                    .is_some_and(|action| text.contains(&action.summary)))
    }))
}

pub(super) async fn web(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    input: &OwnerInput,
    accepted: i64,
) -> Result<Link> {
    let Some(quote) = input
        .context
        .as_ref()
        .and_then(ReplyContext::quote_ref)
        .filter(|quote| quote.is_own_reply && !quote.unavailable)
    else {
        return Ok(Link::unbound(MessageBinding::None, None));
    };
    let Some(id) = quote.message_id.as_deref() else {
        return Ok(Link::unbound(MessageBinding::None, None));
    };
    // Retain old source rows in this lookup. A quoted old revision must not
    // become permission for a new action, even when the wording is similar.
    let sources: Vec<(String, i64)> = sqlx::query_as(
        "SELECT request_id,request_revision FROM ledger_request_sources
         WHERE owner_id=? AND conversation_id=? AND source_id=? LIMIT 2",
    )
    .bind(&candidate.owner)
    .bind(&candidate.conversation)
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let [(request, revision)] = sources.as_slice() else {
        return Ok(Link::unbound(
            if sources.is_empty() {
                MessageBinding::None
            } else {
                MessageBinding::Ambiguous
            },
            None,
        ));
    };
    let request = load_request(tx, &candidate.owner, request.parse().map_err(unavailable)?).await?;
    let ambiguous = || Link::unbound(MessageBinding::Ambiguous, Some(request.id.0));
    if request.revision != *revision
        || request.conversation_id.to_string() != candidate.conversation
    {
        return Ok(ambiguous());
    }
    let Some(source) = super::super::request_source::source(tx, &request, &candidate.owner).await?
    else {
        return Ok(ambiguous());
    };
    if source.reference.id.to_string() != id
        || !source_current(tx, candidate, &request, &source, accepted).await?
        || request
            .expires_ms
            .is_some_and(|expires| expires <= now_ms())
    {
        return Ok(ambiguous());
    }
    if request.state != RequestState::Open {
        return Ok(Link::unbound(MessageBinding::None, Some(request.id.0)));
    }
    let Some(request_number) = parse_request_ref(&request.short_ref) else {
        return Ok(ambiguous());
    };
    let value = if let Some((number, revision, operation, words)) =
        super::super::binding_web::form(&input.text)
    {
        if number != request_number || revision != request.revision {
            return Ok(ambiguous());
        }
        super::super::binding_web::value(&request, operation, words)
    } else {
        value(&request, &input.text)
    };
    let Some(value) = value else {
        return Ok(if discussion(&input.text) {
            Link::unbound(MessageBinding::None, Some(request.id.0))
        } else {
            ambiguous()
        });
    };
    // Canonical current questions use the normal owner response path. Adopted
    // historical questions retain respond.rs's separate QuestionAnchor gate.
    apply_channel(
        tx,
        candidate,
        Named {
            number: request_number,
            request: request.id.0,
            revision: request.revision,
            quoted: true,
        },
        value,
        LedgerChannel::Web,
    )
    .await
}

pub(in crate::ledger) fn discussion(words: &str) -> bool {
    let words = words.trim().trim_end_matches(['.', '!']).to_lowercase();
    words.contains('?')
        || [
            "why",
            "thanks",
            "thank you",
            "looks better",
            "please explain",
            "tell me more",
        ]
        .contains(&words.as_str())
}

pub(super) fn value(request: &LedgerRequest, words: &str) -> Option<ResponseValue> {
    let request_number = parse_request_ref(&request.short_ref)?;
    if discussion(words)
        || request_numbers(words)
            .iter()
            .any(|number| *number != request_number)
    {
        return None;
    }
    match request.kind {
        RequestKind::Approval => approval_decision(words, request_number)
            .zip(request.action.as_ref())
            .map(|(decision, action)| ResponseValue::Approval {
                decision,
                action_digest: action.digest.clone(),
                note: None,
            }),
        RequestKind::Choice => chosen(words, &request.options)
            .map(|option| ResponseValue::Choice { option, note: None }),
        _ => {
            let answer = after_leading_ref(words, request_number);
            super::super::binding_web::explicit_text(answer).or_else(|| {
                approval_decision(answer, request_number)
                    .is_none()
                    .then(|| {
                        binding_text::answer_text(answer).map(|text| ResponseValue::Text { text })
                    })
                    .flatten()
            })
        }
    }
}
