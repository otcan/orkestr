//! Coordinator credentials authorize one enrolled conversation directly.
use super::command::Ctx;
use super::*;

const OPENS_PER_HOUR: i64 = 20;
const HOUR_MS: i64 = 60 * 60 * 1000;

pub(super) fn scoped_key(key: &str) -> bool {
    key.starts_with("coord:")
}

pub(super) async fn check_open_rate(c: &mut Conn, ctx: &Ctx<'_>, scope: &str) -> Result<()> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_command_receipts WHERE owner_id=? AND scope=?
         AND created_ms>? AND kind='request.open' AND scope GLOB 'coordinator:*'",
    )
    .bind(&ctx.owner)
    .bind(scope)
    .bind(ctx.now - HOUR_MS)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    if count >= OPENS_PER_HOUR {
        return Err(ResourceError::Conflict("ledger_coordinator_rate_limit"));
    }
    Ok(())
}

async fn coordinator_owner(c: &mut Conn, token_hash: &str, conversation: &str) -> Result<OwnerId> {
    let owner: String = sqlx::query_scalar(
        "SELECT owner_id FROM service_credentials WHERE token_hash=? AND purpose='coordinator'
         AND conversation_scope=? AND revoked=0 AND expires_at>unixepoch()",
    )
    .bind(token_hash)
    .bind(conversation)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::Unauthorized)?;
    if !enrolled(c, &owner, conversation).await? {
        return Err(ResourceError::Conflict("ledger_not_enrolled"));
    }
    Ok(OwnerId(Uuid::parse_str(&owner).map_err(unavailable)?))
}

impl Store {
    pub(super) async fn ledger_coordinator_scope(
        &self,
        secret: &str,
        conversation: &ConversationId,
        write: bool,
    ) -> Result<(Transaction<'_, Sqlite>, Caller)> {
        if self.authority.is_some()
            || secret.len() != 64
            || !secret.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(ResourceError::Unauthorized);
        }
        let token_hash = crate::digest(secret);
        let id = conversation.to_string();
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let mut owner = coordinator_owner(&mut tx, &token_hash, &id).await?;
        if write {
            tx.commit().await.map_err(unavailable)?;
            tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(unavailable)?;
            owner = coordinator_owner(&mut tx, &token_hash, &id).await?;
        }
        Ok((
            tx,
            Caller::Coordinator {
                owner,
                conversation: conversation.clone(),
            },
        ))
    }

    pub async fn ledger_coordinator_command(
        &self,
        secret: &str,
        conversation: &ConversationId,
        input: CoordinatorCommandEnvelope,
    ) -> Result<LedgerReceipt> {
        let (mut tx, caller) = self
            .ledger_coordinator_scope(secret, conversation, true)
            .await?;
        let command = match input.command {
            CoordinatorCommand::Open(mut open) => {
                let allowed = matches!(
                    open.request_kind,
                    RequestKind::Choice | RequestKind::Information
                );
                if !allowed {
                    return Err(ResourceError::Conflict(
                        "ledger_coordinator_kind_unsupported",
                    ));
                }
                if open.task_id.is_some() {
                    return Err(ResourceError::Invalid);
                }
                open.blocking = false;
                LedgerCommand::RequestOpen(open)
            }
            CoordinatorCommand::Cancel(cancel) => {
                let request_id = match (cancel.request_key, cancel.request_id) {
                    (None, Some(id)) => id,
                    (Some(key), None) if scoped_key(&key) && valid_ledger_key(&key) => {
                        let id: String = sqlx::query_scalar(
                            "SELECT id FROM ledger_requests WHERE owner_id=? AND conversation_id=?
                             AND request_key=? AND asked_by_coordinator=1",
                        )
                        .bind(caller.owner().to_string())
                        .bind(conversation.to_string())
                        .bind(key)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(unavailable)?
                        .ok_or(ResourceError::NotFound)?;
                        LedgerRequestId(Uuid::parse_str(&id).map_err(unavailable)?)
                    }
                    _ => return Err(ResourceError::Invalid),
                };
                LedgerCommand::RequestCancel(RequestCancel {
                    request_id,
                    reason: cancel.reason,
                    expected_request_revision: None,
                })
            }
        };
        let envelope = LedgerCommandEnvelope {
            command_id: input.command_id,
            command,
        };
        let receipt = ledger_apply(&mut tx, &caller, &envelope).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(receipt)
    }

    pub async fn ledger_coordinator_answers(
        &self,
        secret: &str,
        conversation: &ConversationId,
        after: i64,
        limit: u32,
    ) -> Result<Vec<CoordinatorAnswer>> {
        if after < 0 || !(1..=LEDGER_PAGE_MAX).contains(&limit) {
            return Err(ResourceError::Invalid);
        }
        let (mut tx, caller) = self
            .ledger_coordinator_scope(secret, conversation, false)
            .await?;
        // Match the immutable accepted response at the event's revision. The
        // request's current answer pointer can change on a later revision.
        let rows: Vec<(String, i64, i64, String, Option<String>, i64)> = sqlx::query_as(
            "SELECT q.request_key,q.number,e.entity_revision,e.event,r.value,e.sequence
             FROM ledger_events e
             JOIN ledger_requests q ON q.id=e.entity_id AND q.owner_id=e.owner_id
               AND q.conversation_id=e.conversation_id AND q.asked_by_coordinator=1
               AND q.request_key GLOB 'coord:*'
             LEFT JOIN ledger_responses r ON e.event='request.responded' AND r.owner_id=e.owner_id
               AND r.request_id=q.id AND r.request_revision=e.entity_revision AND r.validation='accepted'
             WHERE e.owner_id=? AND e.conversation_id=? AND e.sequence>? AND e.entity='request'
               AND e.event IN ('request.responded','request.cancelled')
             ORDER BY e.sequence LIMIT ?",
        )
        .bind(caller.owner().to_string())
        .bind(conversation.to_string())
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        rows.into_iter()
            .map(
                |(request_key, number, revision, event, response, sequence)| {
                    let response = response
                        .map(|value| serde_json::from_str(&value).map_err(unavailable))
                        .transpose()?;
                    Ok(CoordinatorAnswer {
                        request_key,
                        number,
                        revision,
                        event,
                        response,
                        sequence,
                    })
                },
            )
            .collect()
    }
}
