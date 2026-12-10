use super::plan::{preview, requested_ids};
use super::policy::{enrollment_time, Policy};
use super::token::PlanToken;
use super::*;
use crate::ledger::system_limits::write_limits;
use serde::{Deserialize, Serialize};

const REFUSED: ResourceError = ResourceError::Conflict("enrollment_not_in_plan");

#[derive(Serialize, Deserialize)]
struct Change {
    conversation: ConversationId,
    before: Snapshot,
    after: Snapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undo: Option<EnrollmentUndoOutcome>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Snapshot {
    enrolled_ms: Option<i64>,
    policy: Option<Policy>,
    caps: Option<Caps>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
struct Caps {
    per_hour: u32,
    per_day: u32,
    max_hops: u8,
    updated_ms: i64,
}

impl Caps {
    async fn write(&self, c: &mut Conn, owner: &str, conversation: &str) -> Result<()> {
        let limits = LedgerSystemLimits {
            per_hour: self.per_hour,
            per_day: self.per_day,
            max_hops: self.max_hops,
        };
        write_limits(c, owner, conversation, Some(&limits), self.updated_ms).await
    }
}

impl Snapshot {
    async fn read(c: &mut Conn, owner: &str, conversation: &str) -> Result<Self> {
        Ok(Self {
            enrolled_ms: enrollment_time(c, owner, conversation).await?,
            policy: Policy::read(c, owner, conversation).await?,
            caps: sqlx::query_as("SELECT per_hour,per_day,max_hops,updated_ms FROM ledger_system_limits WHERE owner_id=? AND conversation_id=?")
                .bind(owner).bind(conversation).fetch_optional(c).await.map_err(unavailable)?,
        })
    }

    async fn restore(&self, c: &mut Conn, owner: &str, conversation: &str) -> Result<()> {
        sqlx::query("DELETE FROM ledger_enrollments WHERE owner_id=? AND conversation_id=?")
            .bind(owner)
            .bind(conversation)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        if let Some(policy) = &self.policy {
            policy.write(c, owner, conversation).await?;
        } else {
            sqlx::query(
                "DELETE FROM ledger_enrollment_policy WHERE owner_id=? AND conversation_id=?",
            )
            .bind(owner)
            .bind(conversation)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        }
        match &self.caps {
            Some(caps) => caps.write(c, owner, conversation).await,
            None => write_limits(c, owner, conversation, None, 0).await,
        }
    }
}

impl Store {
    pub async fn apply_task_center_enrollment(
        &self,
        credential: &str,
        owner: &OwnerId,
        request: &EnrollmentApplyRequest,
        rules: &EnrollmentRules,
        enabled: bool,
    ) -> Result<EnrollmentBatch> {
        let mut tx = self
            .ledger_session_scope(credential, owner, enabled, true)
            .await?;
        if !enabled {
            return Err(ResourceError::Conflict("enrollment_apply_disabled"));
        }
        let selected = requested_ids(&request.conversations)?;
        if selected.is_empty() {
            return Err(ResourceError::Invalid);
        }
        let now = now_ms();
        let (token, digest) = PlanToken::parse(&request.plan_token, now)?;
        let replay_key = serde_json::to_string(&(credential, &request.plan_token, &request.plan))
            .map_err(unavailable)?;
        let token_hash = crate::digest(&replay_key);
        if let Some((stored_hash, snapshots, undone_ms)) =
            sqlx::query_as::<_, (String, String, Option<i64>)>(
                "SELECT token_hash,snapshots,undone_ms
                FROM ledger_enrollment_batches WHERE owner_id=? AND batch_id=?",
            )
            .bind(owner.to_string())
            .bind(token.batch_id.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?
        {
            if stored_hash != token_hash || undone_ms.is_some() {
                return Err(ResourceError::Conflict("enrollment_plan_used"));
            }
            let changes: Vec<Change> = serde_json::from_str(&snapshots).map_err(unavailable)?;
            let conversations: Vec<_> = changes
                .into_iter()
                .map(|change| change.conversation)
                .collect();
            if requested_ids(&conversations)? != selected {
                return Err(ResourceError::Conflict("enrollment_plan_used"));
            }
            tx.commit().await.map_err(unavailable)?;
            return Ok(EnrollmentBatch {
                batch_id: token.batch_id,
                conversations,
                undone: false,
            });
        }
        let plan = preview(&mut tx, owner, &request.plan, rules).await?;
        token.verify(owner, credential, &request.plan, &plan.items, &digest)?;
        let mut changes = Vec::new();
        let source = request
            .plan
            .wave
            .map_or_else(|| "manual".into(), |wave| format!("wave:{wave}"));
        let owner = owner.to_string();
        for conversation in &request.conversations {
            if !plan.items.iter().any(|item| {
                item.action == EnrollmentPlanAction::Enroll && item.conversation.id == *conversation
            }) {
                return Err(REFUSED);
            }
        }
        for conversation in &request.conversations {
            changes.push(enroll(&mut tx, &owner, conversation, &source, now).await?);
        }
        sqlx::query("INSERT INTO ledger_enrollment_batches(owner_id,batch_id,source,token_hash,snapshots,applied_ms) VALUES(?,?,?,?,?,?)")
            .bind(&owner).bind(token.batch_id.to_string()).bind(&source).bind(token_hash)
            .bind(serde_json::to_string(&changes).map_err(unavailable)?).bind(now)
            .execute(&mut *tx).await.map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(EnrollmentBatch {
            batch_id: token.batch_id,
            conversations: request.conversations.clone(),
            undone: false,
        })
    }

    pub async fn undo_task_center_enrollment(
        &self,
        credential: &str,
        owner: &OwnerId,
        batch_id: Uuid,
    ) -> Result<EnrollmentUndoResponse> {
        let mut tx = self
            .ledger_session_scope(credential, owner, true, true)
            .await?;
        let owner = owner.to_string();
        let (snapshots, undone_ms): (String, Option<i64>) = sqlx::query_as("SELECT snapshots,undone_ms FROM ledger_enrollment_batches WHERE owner_id=? AND batch_id=?")
            .bind(&owner).bind(batch_id.to_string()).fetch_optional(&mut *tx).await
            .map_err(unavailable)?.ok_or(ResourceError::NotFound)?;
        let mut changes: Vec<Change> = serde_json::from_str(&snapshots).map_err(unavailable)?;
        let conversations = changes
            .iter()
            .map(|change| change.conversation.clone())
            .collect();
        if undone_ms.is_none() {
            // Goals may have been enabled since this batch enrolled a chat.
            // Deleting that enrollment would cascade to the newer opt-in.
            let has_goal_settings: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='ledger_goal_settings')",
            )
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
            for change in &mut changes {
                let conversation = change.conversation.to_string();
                let changed = Snapshot::read(&mut tx, &owner, &conversation).await? != change.after
                    || (has_goal_settings
                        && sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS(SELECT 1 FROM ledger_goal_settings WHERE owner_id=? AND conversation_id=?)",
                        )
                        .bind(&owner)
                        .bind(&conversation)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(unavailable)?);
                change.undo = Some(if changed {
                    EnrollmentUndoOutcome::Skipped {
                        reason: EnrollmentUndoSkipReason::EnrollmentBatchChanged,
                    }
                } else {
                    change
                        .before
                        .restore(&mut tx, &owner, &conversation)
                        .await?;
                    EnrollmentUndoOutcome::Restored
                });
            }
            sqlx::query(
                "UPDATE ledger_enrollment_batches SET undone_ms=?, snapshots=? WHERE owner_id=? AND batch_id=?",
            )
            .bind(now_ms())
            .bind(serde_json::to_string(&changes).map_err(unavailable)?)
            .bind(&owner)
            .bind(batch_id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(EnrollmentUndoResponse {
            batch: EnrollmentBatch {
                batch_id,
                conversations,
                undone: true,
            },
            results: changes
                .into_iter()
                .map(|change| EnrollmentUndoItem {
                    conversation: change.conversation,
                    // Legacy completed undos were all-or-nothing.
                    outcome: change.undo.unwrap_or(EnrollmentUndoOutcome::Restored),
                })
                .collect(),
        })
    }
}

async fn enroll(
    c: &mut Conn,
    owner: &str,
    conversation: &ConversationId,
    source: &str,
    now: i64,
) -> Result<Change> {
    let id = conversation.to_string();
    let before = Snapshot::read(c, owner, &id).await?;
    if before.enrolled_ms.is_some() {
        return Err(REFUSED);
    }
    sqlx::query(
        "INSERT INTO ledger_enrollments(owner_id,conversation_id,enrolled_ms) VALUES(?,?,?)",
    )
    .bind(owner)
    .bind(&id)
    .bind(now)
    .execute(&mut *c)
    .await
    .map_err(unavailable)?;
    let policy =
        Policy::begin_enrollment(before.policy.clone(), c, owner, &id, source, now).await?;
    let caps = Caps {
        per_hour: 0,
        per_day: 0,
        max_hops: 0,
        updated_ms: now,
    };
    caps.write(c, owner, &id).await?;
    Ok(Change {
        conversation: conversation.clone(),
        before,
        undo: None,
        after: Snapshot {
            enrolled_ms: Some(now),
            policy: Some(policy),
            caps: Some(caps),
        },
    })
}
