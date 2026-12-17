//! The authenticated, attributed admission of one owner input inside the
//! caller's write transaction (`Store::admit_with_request_source` and the
//! Task Ledger's web-answer continuation share it).
use super::*;
use crate::coordinator_attachment::Heartbeat;
use orkestr_v2_contracts::{ledger::WhatsappLedgerReply, MessageRequest, OwnerInputSource};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntakeRoute {
    Internal,
    Messages,
    WebComposer,
}

pub(super) fn admission_arguments_valid(
    reply_to: Option<&ReplyTo>,
    expected_provider_generation: Option<i64>,
    continuation_source_run_id: Option<&orkestr_v2_contracts::RunId>,
) -> bool {
    !(expected_provider_generation.is_some_and(|generation| generation < 0)
        || (continuation_source_run_id.is_some() && expected_provider_generation.is_none())
        || reply_to.is_some_and(|r| !r.valid()))
}

/// The authenticated, attributed admission inside the caller's write
/// transaction: message, request source, source fence, author, reply-to and
/// (for a fenced continuation with a credential) the Core-owned
/// `source-continuation:<event>` window intent. On `Err` the caller must roll
/// back (or drop) the transaction; the caller commits and wakes the inbox.
/// `ledger_answer`: the Task Ledger admits the owner's own web answer, which
/// may also be fenced to a run a system Stop cut while its session stays live
/// (`ledger::fence::run_survives_system_stop`); every other caller passes
/// false.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn admit_with_request_source_in(
    tx: &mut sqlx::SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    input: &MessageInput,
    reply_to: Option<&ReplyTo>,
    expected_provider_generation: Option<i64>,
    continuation_source_run_id: Option<&orkestr_v2_contracts::RunId>,
    author: Option<InputAuthor>,
    credential: Option<&str>,
    released: Option<&crate::source_context::ReleasedContinuation>,
    ledger_answer: bool,
    route: IntakeRoute,
    whatsapp: Option<WhatsappLedgerReply>,
) -> Result<Admission> {
    if !admission_arguments_valid(
        reply_to,
        expected_provider_generation,
        continuation_source_run_id,
    ) {
        return Err(StoreError::Invalid);
    }
    let source = if let Some(credential) = credential {
        let hash = digest(credential);
        let row = sqlx::query("SELECT kind,service_credential_id FROM auth_sessions WHERE token_hash=? AND owner_id=? AND expires_at>unixepoch()")
                .bind(&hash).bind(owner.to_string()).fetch_optional(&mut *tx).await.map_err(db)?
                .ok_or(StoreError::NotFound)?;
        Some((
            hash,
            row.get::<String, _>("kind"),
            row.get::<Option<String>, _>("service_credential_id"),
        ))
    } else {
        None
    };
    let adapter_owner = route != IntakeRoute::Internal
        && author == Some(InputAuthor::Owner)
        && source
            .as_ref()
            .is_some_and(|(_, kind, service)| kind == "service_browser" && service.is_some());
    // Composer intent also needs an interactive session, canonical key and
    // owner author. A password-backed relay can otherwise share that shape.
    let web_owner = route == IntakeRoute::WebComposer
        && author == Some(InputAuthor::Owner)
        && expected_provider_generation.is_none()
        && message_origin(&input.client_message_id) == "web"
        && source
            .as_ref()
            .is_some_and(|(_, kind, service)| kind == "browser" && service.is_none());
    let owner_input_source = if adapter_owner {
        Some("whatsapp_adapter")
    } else {
        web_owner.then_some("web_composer")
    };
    // The adapter gets footer evidence through the service session's footer
    // endpoint. A generic browser or bearer cannot attach it to a message.
    let whatsapp = whatsapp.filter(|evidence| {
        adapter_owner
            && evidence.valid()
            && (!evidence.quoted
                || reply_to.is_some_and(|quote| {
                    quote.is_own_reply && !quote.unavailable && quote.message_id.is_some()
                }))
    });
    // Transport quotes can name WhatsApp-only messages. Other HTTP callers
    // can quote only a message Core can resolve in this conversation.
    let adapter_session = source
        .as_ref()
        .is_some_and(|(_, kind, service)| kind == "service_browser" && service.is_some());
    let resolved = match reply_to {
        Some(quote) if route != IntakeRoute::Internal && !adapter_session => {
            Some(super::web_quote::resolve(tx, owner, conversation, input, quote).await?)
        }
        _ => None,
    };
    let (input, reply_to) = resolved
        .as_ref()
        .map_or((input, reply_to), |(input, quote)| (input, quote.as_ref()));
    let admission = admit_in_transaction(&mut *tx, owner, conversation, input).await?;
    if let (Some((hash, kind, service)), false) = (source, admission.duplicate) {
        sqlx::query("INSERT INTO message_request_sources(message_id,owner_id,session_kind,credential_hash,service_credential_id,owner_input_source) VALUES(?,?,?,?,?,?)")
                .bind(admission.receipt.message_id.to_string()).bind(owner.to_string())
                .bind(kind).bind(hash).bind(service).bind(owner_input_source)
                .execute(&mut *tx).await.map_err(db)?;
    }
    if !admission.duplicate {
        if let Some(expected) = expected_provider_generation {
            let current: Option<i64> = sqlx::query_scalar(
                    "SELECT provider_generation FROM conversation_settings WHERE conversation_id=? AND owner_id=?",
                )
                .bind(conversation.to_string())
                .bind(owner.to_string())
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
            if current.unwrap_or(0) != expected {
                // Dropping this transaction rolls back message, event,
                // inbox, outbox and conversation watermark together.
                return Err(StoreError::ProviderGenerationMismatch);
            }
        }
        if let Some(run) = continuation_source_run_id {
            // Every provider handoff retires prior Fast/Deep bindings. This
            // also fences an away-and-back handoff before the adapter froze
            // the current generation: provider names alone cannot prove it.
            let current = crate::source_context::source_binding_is_current(
                &mut *tx,
                owner,
                conversation,
                run,
            )
            .await?;
            // ORK-792: one continuation of a run a recorded release cut.
            let released = match released {
                Some(grant)
                    if !current
                        && &grant.source_run_id == run
                        && Some(grant.provider_generation) == expected_provider_generation =>
                {
                    crate::source_context::source_binding_released_once(
                        &mut *tx,
                        owner,
                        conversation,
                        run,
                        None,
                    )
                    .await?
                }
                _ => false,
            };
            // ORK-886: the owner's ledger answer after a system Stop of the
            // run (before any later turn ran, or on an owner Resume).
            let answer = !current
                && !released
                && ledger_answer
                && crate::ledger::fence::run_survives_system_stop(
                    &mut *tx,
                    owner,
                    conversation,
                    run,
                )
                .await?;
            if !current && !released && !answer {
                // ORK-843: its own code, not provider_generation_changed:
                // the provider generation matched; the source run did not.
                return Err(StoreError::SourceSuperseded);
            }
            // This is original-transaction evidence, not a later adapter's
            // claim. A duplicate POST must never acquire missing fences.
            sqlx::query("INSERT INTO source_admission_fences(message_id,expected_provider_generation,source_run_id,source_native_session_id,source_provider,source_binding_generation) SELECT ?,?,r.id,r.native_session_id,r.provider_kind,r.binding_generation FROM production_runs r WHERE r.id=? AND r.owner_id=? AND r.conversation_id=?")
                    .bind(admission.receipt.message_id.to_string()).bind(expected_provider_generation)
                    .bind(run.to_string()).bind(owner.to_string()).bind(conversation.to_string())
                    .execute(&mut *tx).await.map_err(db)?;
        }
    }
    if let (Some(author), false) = (author, admission.duplicate) {
        sqlx::query("INSERT OR IGNORE INTO message_authors(message_id,author) VALUES (?,?)")
            .bind(admission.receipt.message_id.to_string())
            .bind(author.as_str())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    let reply_context = if admission.duplicate {
        None
    } else {
        match whatsapp {
            Some(whatsapp) => Some(ReplyContext::Whatsapp {
                quote: reply_to.cloned(),
                whatsapp,
            }),
            None => reply_to.cloned().map(ReplyContext::Quote),
        }
    };
    if let Some(reply_context) = reply_context {
        // Reply evidence is committed with the original authenticated input.
        sqlx::query("INSERT OR IGNORE INTO message_reply_to(message_id,reply_to) VALUES (?,?)")
            .bind(admission.receipt.message_id.to_string())
            .bind(serde_json::to_string(&reply_context).map_err(|_| StoreError::Invalid)?)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    if !admission.duplicate && owner_input_source.is_some() {
        crate::ledger::task_intake::on_admission(
            tx,
            owner,
            conversation,
            admission.receipt.message_id.0,
            &input.text,
        )
        .await?;
    }
    let retired_alias = !admission.duplicate
        && crate::production_runtime::cut_release::host_results::retire_delivered_alias(
            tx,
            owner,
            conversation,
            &input.client_message_id,
            &admission.receipt.message_id,
        )
        .await
        .map_err(|_| StoreError::Unavailable)?;
    if !retired_alias
        && !admission.duplicate
        && credential.is_some()
        && continuation_source_run_id.is_some()
    {
        crate::source_continuation::enqueue(
            &mut *tx,
            owner,
            conversation,
            input,
            &admission.receipt,
        )
        .await?;
    }
    Ok(admission)
}

impl Store {
    /// Admit an HTTP message. A verified owner from the adapter service
    /// session is eligible to carry ledger replies.
    pub async fn admit_message_request(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        mut request: MessageRequest,
        released: Option<&crate::source_context::ReleasedContinuation>,
    ) -> Result<Admission> {
        let author = request.author;
        let expected = request.expected_provider_generation;
        let run = request.continuation_source_run_id.clone();
        let route = if request.owner_input_source == Some(OwnerInputSource::WebComposer) {
            IntakeRoute::WebComposer
        } else {
            IntakeRoute::Messages
        };
        let heartbeat = if author == Some(InputAuthor::Owner)
            && expected.is_none()
            && run.is_none()
            && request.retry_of.is_none()
        {
            self.coordinator_attachment(conversation)
                .await
                .map(|(beat, _)| beat)
        } else {
            None
        };
        let whatsapp = request.whatsapp_ledger_reply.take();
        let (input, reply) = request.into_parts();
        self.admit_with_request_source(
            owner,
            conversation,
            &input,
            reply.as_ref(),
            expected,
            run.as_ref(),
            author,
            Some(credential),
            released,
            route,
            whatsapp,
            heartbeat,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn admit_with_request_source(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        input: &MessageInput,
        reply_to: Option<&ReplyTo>,
        expected_provider_generation: Option<i64>,
        continuation_source_run_id: Option<&orkestr_v2_contracts::RunId>,
        author: Option<InputAuthor>,
        credential: Option<&str>,
        released: Option<&crate::source_context::ReleasedContinuation>,
        route: IntakeRoute,
        whatsapp: Option<WhatsappLedgerReply>,
        heartbeat: Option<Heartbeat>,
    ) -> Result<Admission> {
        if !admission_arguments_valid(
            reply_to,
            expected_provider_generation,
            continuation_source_run_id,
        ) {
            return Err(StoreError::Invalid);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let mut admission = admit_with_request_source_in(
            &mut tx,
            owner,
            conversation,
            input,
            reply_to,
            expected_provider_generation,
            continuation_source_run_id,
            author,
            credential,
            released,
            false,
            route,
            whatsapp,
        )
        .await?;
        if route != IntakeRoute::Internal {
            // Retirement checks the submitted body for reserved note headers.
            // The canonical quote and any adapter evidence are already stored.
            admission.receipt.disposition = coordinator::disposition(
                &mut tx,
                owner,
                conversation,
                input,
                &admission,
                heartbeat,
            )
            .await?;
        }
        if route != IntakeRoute::Internal
            && !admission.duplicate
            && admission.receipt.disposition.is_none()
            && crate::ledger::bind_natural_reply_on_admission(
                &mut tx,
                &owner.to_string(),
                &conversation.to_string(),
                admission.receipt.message_id.0,
            )
            .await
            .map_err(db)?
        {
            crate::ledger::ledger_attention_on_owner_input(
                &mut tx,
                &owner.to_string(),
                &conversation.to_string(),
                admission.receipt.message_id.0,
            )
            .await
            .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        if !admission.duplicate {
            if admission.receipt.disposition.is_some() {
                crate::store_diagnostics::coordinator_input_retired(conversation);
            }
            self.changes.wake_inbox(conversation);
        }
        Ok(admission)
    }
}
