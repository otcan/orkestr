//! Adapter-only task reads and owner-proven WhatsApp status commands.
use super::command::Ctx;
use super::source::{require_adapter_input, task_input};
use super::task_links::numbered_goals;
use super::*;
use orkestr_v2_contracts::task_center::TaskCenterState;
use sqlx::Row;

mod wait_text;

impl Store {
    async fn whatsapp_task_scope(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        write: bool,
    ) -> Result<(Transaction<'_, Sqlite>, String)> {
        let mut tx = self
            .owner_scope(credential, owner, conversation, write)
            .await?;
        let service = adapter_service(&mut tx, credential, owner).await?;
        Ok((tx, service))
    }

    pub async fn ledger_whatsapp_tasks(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<WhatsappOpenTasks> {
        let (mut tx, _) = self
            .whatsapp_task_scope(credential, owner, conversation, false)
            .await?;
        let me = owner.to_string();
        let here = conversation.to_string();
        let rows = sqlx::query(&format!(
            "{} WHERE t.owner_id=? AND t.conversation_id=? AND t.lifecycle IN {OPEN_TASK_STATES} ORDER BY t.number",
            rows::TASK_SELECT,
        )).bind(&me).bind(&here).fetch_all(&mut *tx).await.map_err(unavailable)?;
        let links: std::collections::BTreeMap<String, i64> =
            sqlx::query_as::<_, (String, i64)>(&format!(
                "WITH numbered AS ({})
             SELECT l.task_id,n.number FROM numbered n JOIN ledger_task_goal_links l
             ON l.goal_id=n.id AND l.owner_id=?1",
                numbered_goals(),
            ))
            .bind(&me)
            .bind(&here)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?
            .into_iter()
            .collect();
        let now = now_ms();
        let mut statuses = task_center::open_task_statuses(&mut tx, &me, &here, now).await?;
        let mut summary = WhatsappOpenTasks {
            tasks: Vec::with_capacity(rows.len()),
            open_count: rows.len() as u64,
            waiting_count: 0,
            stalled_count: 0,
            due_count: 0,
        };
        for row in &rows {
            let task = rows::task(row)?;
            let t_number = row.try_get("number").map_err(unavailable)?;
            let due_ms = task.deadline_ms;
            let due = due_ms.is_some_and(|due| due <= now);
            let state = match task.display {
                _ if due => WhatsappTaskState::Due,
                DisplayState::NeedsRecovery => WhatsappTaskState::Stalled,
                DisplayState::Planned => WhatsappTaskState::Planned,
                _ => WhatsappTaskState::Waiting,
            };
            let status = statuses
                .remove(&t_number)
                .ok_or(ResourceError::Unavailable)?;
            summary.due_count += u64::from(due);
            summary.waiting_count += u64::from(status.state == TaskCenterState::Waiting);
            summary.stalled_count += u64::from(status.state == TaskCenterState::Stalled);
            let (waiting_reason, resume_condition) = if let Some((wait, waiting_for)) = status.wait
            {
                wait_detail(&wait, waiting_for.as_deref())
            } else {
                (None, None)
            };
            summary.tasks.push(WhatsappOpenTask {
                t_number,
                title: task.title,
                goal_n: links.get(&task.id.to_string()).copied(),
                state,
                due_ms,
                waiting_reason,
                resume_condition,
            });
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(summary)
    }

    pub async fn ledger_whatsapp_task_command(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        cmd: &WhatsappTaskCommand,
    ) -> Result<LedgerReceipt> {
        if !valid_ledger_key(&cmd.command_id) || cmd.source_message_id.is_nil() || cmd.task_n <= 0 {
            return Err(ResourceError::Invalid);
        }
        let (mut tx, service) = self
            .whatsapp_task_scope(credential, owner, conversation, true)
            .await?;
        let me = owner.to_string();
        let here = conversation.to_string();
        let found = owner_message(&mut tx, &me, &here, cmd.source_message_id).await?;
        require_adapter_input(&found)?;
        let same_adapter: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM message_request_sources
             WHERE owner_id=? AND message_id=? AND service_credential_id=?)",
        )
        .bind(&me)
        .bind(cmd.source_message_id.to_string())
        .bind(&service)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if !same_adapter {
            return Err(ResourceError::Unauthorized);
        }
        let scope = format!("whatsapp-task:{here}");
        let digest = crate::digest(&serde_json::to_string(cmd).map_err(unavailable)?);
        if let Some(receipt) = replay(&mut tx, &me, &scope, &cmd.command_id, &digest).await? {
            return Ok(receipt);
        }
        let consumed = sqlx::query(
            "INSERT INTO ledger_message_links(owner_id,message_id,conversation_id,binding,considered_ms)
             VALUES(?,?,?,'none',?) ON CONFLICT(owner_id,message_id) DO NOTHING",
        )
        .bind(&me)
        .bind(cmd.source_message_id.to_string())
        .bind(&here)
        .bind(now_ms())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        if consumed == 0 {
            return Err(ResourceError::Conflict("ledger_source_already_used"));
        }
        let input = task_input(&mut tx, cmd.source_message_id, &found)
            .await?
            .ok_or(ResourceError::Conflict("ledger_source_not_owner"))?;
        if super::whatsapp_binding::task_command(&input.text) != Some((cmd.kind, cmd.task_n)) {
            return Err(ResourceError::Conflict("ledger_source_not_task_command"));
        }
        let task: Option<(String, i64)> = sqlx::query_as(
            "SELECT id,revision FROM ledger_tasks WHERE owner_id=? AND conversation_id=? AND number=? AND created_ms<=?",
        ).bind(&me).bind(&here).bind(cmd.task_n).bind(input.accepted_ms.unwrap_or_default())
            .fetch_optional(&mut *tx).await.map_err(unavailable)?;
        let (id, revision) = task.ok_or(ResourceError::NotFound)?;
        let caller = Caller::Owner {
            owner: owner.clone(),
            channel: LedgerChannel::Whatsapp,
            source_message: Some(cmd.source_message_id),
            binding: None,
        };
        let ctx = Ctx {
            caller: &caller,
            command_id: &cmd.command_id,
            owner: me,
            now: now_ms(),
        };
        let (mut receipt, _) = super::task_owner::edit(
            &mut tx,
            &ctx,
            &TaskOwnerEdit {
                task_id: LedgerTaskId(Uuid::parse_str(&id).map_err(unavailable)?),
                expected_revision: revision,
                title: None,
                status: Some(match cmd.kind {
                    WhatsappTaskCommandKind::Done => OwnerTaskStatus::Done,
                    WhatsappTaskCommandKind::Drop => OwnerTaskStatus::Dropped,
                }),
                done_when: None,
                due_ms: None,
                goal_id: None,
            },
        )
        .await?;
        receipt.event_sequence = event_sequence(&mut tx, &ctx.owner).await?;
        store_receipt(&mut tx, &ctx.owner, &scope, &digest, &receipt, ctx.now).await?;
        tx.commit().await.map_err(unavailable)?;
        if receipt.applied {
            self.changes.wake_inbox(conversation);
        }
        Ok(receipt)
    }
}

fn wait_detail(wait: &RecordedWait, waiting_for: Option<&str>) -> (Option<String>, Option<String>) {
    let first = match wait {
        RecordedWait::Conditions { conditions } => conditions.first(),
        _ => None,
    };
    let reason = first
        .map(|condition| condition.reason.as_str())
        .or(waiting_for)
        .and_then(wait_text::sanitize);
    let condition = first.and_then(|condition| wait_text::sanitize(&condition.condition));
    (reason, condition)
}

const OPEN_TASK_STATES: &str = "('planned','active')";

pub(super) async fn open_task_count(c: &mut Conn, owner: &str, conversation: &str) -> Result<u64> {
    let count: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM ledger_tasks
         WHERE owner_id=? AND conversation_id=? AND lifecycle IN {OPEN_TASK_STATES}",
    ))
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    u64::try_from(count).map_err(unavailable)
}

/// Specialized service credentials do not expose the WhatsApp ledger.
pub(super) async fn adapter_service(
    c: &mut Conn,
    credential: &str,
    owner: &OwnerId,
) -> Result<String> {
    sqlx::query_scalar(
        "SELECT k.id FROM auth_sessions s JOIN service_credentials k
           ON k.id=s.service_credential_id AND k.owner_id=s.owner_id
         WHERE s.token_hash=? AND s.owner_id=? AND s.kind='service_browser'
           AND s.expires_at>unixepoch() AND k.revoked=0 AND k.expires_at>unixepoch()
           AND k.purpose IS NULL",
    )
    .bind(crate::digest(credential))
    .bind(owner.to_string())
    .fetch_optional(c)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::Unauthorized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_detail_omits_blank_values_after_cleaning() {
        let wait = RecordedWait::Conditions {
            conditions: vec![RecordedCondition {
                reason: " \t \u{00a0}".into(),
                condition: " \u{200b}\u{202e}".into(),
                actor: ResponsibleParty::Unknown,
                evidence_ids: vec![],
            }],
        };
        assert_eq!(wait_detail(&wait, Some("Task paused")), (None, None));
    }
}
