//! The authenticated, attributed admission of one owner input inside the
//! caller's write transaction (`Store::admit_with_request_source` and the
//! Task Ledger's web-answer continuation share it).
use super::*;
use crate::coordinator_attachment::Heartbeat;
use crate::source_context::owner_retry;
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
    let adapter_service = source
        .as_ref()
        .and_then(|(_, _, service)| service.as_deref())
        .filter(|_| adapter_owner);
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
    let admission = admit_in_transaction(&mut *tx, owner, conversation, input).await?;
    if let (Some((hash, kind, service)), false) = (&source, admission.duplicate) {
        sqlx::query("INSERT INTO message_request_sources(message_id,owner_id,session_kind,credential_hash,service_credential_id,owner_input_source) VALUES(?,?,?,?,?,?)")
                .bind(admission.receipt.message_id.to_string()).bind(owner.to_string())
                .bind(kind).bind(hash).bind(service.as_deref()).bind(owner_input_source)
                .execute(&mut *tx).await.map_err(db)?;
    }
    if let (Some(author), false) = (author, admission.duplicate) {
        sqlx::query("INSERT OR IGNORE INTO message_authors(message_id,author) VALUES (?,?)")
            .bind(admission.receipt.message_id.to_string())
            .bind(author.as_str())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    let mut interrupted_owner_retry = false;
    if let (Some(run), Some(service)) = (continuation_source_run_id, adapter_service) {
        if admission.duplicate
            && !owner_retry::replay_matches(
                tx,
                &admission.receipt.message_id,
                run,
                expected_provider_generation,
                service,
            )
            .await?
        {
            return Err(StoreError::SourceSuperseded);
        }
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
            let source_service = owner_retry::source_service(tx, owner, conversation, run).await?;
            let release_granted = released.is_some_and(|grant| {
                &grant.source_run_id == run
                    && Some(grant.provider_generation) == expected_provider_generation
            });
            if let Some(service) = adapter_service {
                if source_service.as_deref() != Some(service)
                    || !owner_retry::eligible(
                        tx,
                        owner,
                        conversation,
                        run,
                        &admission.receipt.message_id,
                        service,
                        owner_retry::Interruption {
                            release: release_granted,
                            lapse: true,
                        },
                    )
                    .await?
                {
                    return Err(StoreError::SourceSuperseded);
                }
                interrupted_owner_retry = true;
            } else {
                let current =
                    crate::source_context::source_binding_is_current(tx, owner, conversation, run)
                        .await?;
                // Reserve the recorded cut of a WhatsApp owner input for its
                // owner retry. A host-tool result has its ordinary live/accepted
                // source path, but cannot take the release grant for that input.
                let released = !current
                    && release_granted
                    && source_service.is_none()
                    && crate::source_context::source_binding_released_once(
                        tx,
                        owner,
                        conversation,
                        run,
                        None,
                    )
                    .await?;
                let answer = !current
                    && !released
                    && ledger_answer
                    && crate::ledger::fence::run_survives_system_stop(tx, owner, conversation, run)
                        .await?;
                if !current && !released && !answer {
                    return Err(StoreError::SourceSuperseded);
                }
            }
            // This is original-transaction evidence, not a later adapter's
            // claim. A duplicate POST must never acquire missing fences.
            sqlx::query("INSERT INTO source_admission_fences(message_id,expected_provider_generation,source_run_id,source_native_session_id,source_provider,source_binding_generation) SELECT ?,?,r.id,r.native_session_id,r.provider_kind,r.binding_generation FROM production_runs r WHERE r.id=? AND r.owner_id=? AND r.conversation_id=?")
                    .bind(admission.receipt.message_id.to_string()).bind(expected_provider_generation)
                    .bind(run.to_string()).bind(owner.to_string()).bind(conversation.to_string())
                    .execute(&mut *tx).await.map_err(db)?;
        }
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
    if !admission.duplicate && credential.is_some() && continuation_source_run_id.is_some() {
        crate::source_continuation::enqueue(
            &mut *tx,
            owner,
            conversation,
            input,
            &admission.receipt,
            interrupted_owner_retry,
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
