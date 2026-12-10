use super::*;
use serde::{Deserialize, Serialize};

/// Boolean predicate for a ledger enrollment alias `n`.
pub(crate) const PARTICIPATING: &str = "NOT EXISTS(
    SELECT 1 FROM ledger_enrollment_policy p WHERE p.owner_id=n.owner_id
    AND p.conversation_id=n.conversation_id AND p.opted_out=1)";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub(super) struct Policy {
    opted_out: bool,
    source: Option<String>,
    footer_mode: String,
    caps_zero: bool,
    binding_floor: i64,
    updated_ms: i64,
    revision: String,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            opted_out: false,
            source: None,
            footer_mode: "compact".into(),
            caps_zero: false,
            binding_floor: 0,
            updated_ms: 0,
            revision: String::new(),
        }
    }
}

impl Policy {
    pub(super) async fn read(
        c: &mut Conn,
        owner: &str,
        conversation: &str,
    ) -> Result<Option<Self>> {
        sqlx::query_as("SELECT opted_out,source,footer_mode,caps_zero,binding_floor,updated_ms,revision FROM ledger_enrollment_policy WHERE owner_id=? AND conversation_id=?")
            .bind(owner).bind(conversation).fetch_optional(c).await.map_err(unavailable)
    }

    pub(super) async fn write(&self, c: &mut Conn, owner: &str, conversation: &str) -> Result<()> {
        sqlx::query("INSERT INTO ledger_enrollment_policy(owner_id,conversation_id,opted_out,source,footer_mode,caps_zero,binding_floor,updated_ms,revision)
            VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(owner_id,conversation_id) DO UPDATE SET
            opted_out=excluded.opted_out,source=excluded.source,footer_mode=excluded.footer_mode,caps_zero=excluded.caps_zero,
            binding_floor=excluded.binding_floor,updated_ms=excluded.updated_ms,revision=excluded.revision")
            .bind(owner).bind(conversation).bind(self.opted_out).bind(&self.source).bind(&self.footer_mode)
            .bind(self.caps_zero).bind(self.binding_floor).bind(self.updated_ms).bind(&self.revision)
            .execute(c).await.map_err(unavailable)?;
        Ok(())
    }

    pub(super) async fn begin_enrollment(
        previous: Option<Self>,
        c: &mut Conn,
        owner: &str,
        conversation: &str,
        source: &str,
        now: i64,
    ) -> Result<Self> {
        let mut policy = previous.unwrap_or_default();
        policy.source = Some(source.into());
        policy.caps_zero = true;
        policy.binding_floor = watermark(c, owner, conversation).await?;
        policy.revise(now);
        policy.write(c, owner, conversation).await?;
        Ok(policy)
    }

    fn revise(&mut self, now: i64) {
        self.updated_ms = now;
        self.revision = Uuid::new_v4().to_string();
    }

    fn view(
        policy: Option<Self>,
        conversation: ConversationId,
        enrollment_ms: Option<i64>,
    ) -> EnrollmentPolicy {
        let enrolled = enrollment_ms.is_some();
        let updated_ms = policy.as_ref().map(|p| p.updated_ms).or(enrollment_ms);
        let policy = policy.unwrap_or_default();
        EnrollmentPolicy {
            conversation,
            enrolled: enrolled && !policy.opted_out,
            opted_out: policy.opted_out,
            source: policy.source.or_else(|| enrolled.then(|| "manual".into())),
            footer_mode: if policy.footer_mode == "off" {
                FooterMode::Off
            } else {
                FooterMode::Compact
            },
            system_caps_zero_at_enrollment: policy.caps_zero,
            updated_ms,
        }
    }
}

async fn watermark(c: &mut Conn, owner: &str, conversation: &str) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT coalesce(max(sequence),0) FROM messages WHERE owner_id=? AND conversation_id=?",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

pub(in crate::ledger) async fn footer_enabled(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
) -> Result<bool> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM ledger_enrollments n
        WHERE owner_id=? AND conversation_id=? AND {PARTICIPATING}
        AND NOT EXISTS(SELECT 1 FROM ledger_enrollment_policy p WHERE p.owner_id=n.owner_id
        AND p.conversation_id=n.conversation_id AND p.footer_mode='off'))"
    ))
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

pub(in crate::ledger) async fn enrollment_time(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
) -> Result<Option<i64>> {
    sqlx::query_scalar(
        "SELECT enrolled_ms FROM ledger_enrollments WHERE owner_id=? AND conversation_id=?",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_optional(c)
    .await
    .map_err(unavailable)
}

impl Store {
    pub async fn task_center_enrollment_policy(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<EnrollmentPolicy> {
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        crate::conversation_resources::owned(&mut tx, owner, conversation).await?;
        let (owner, id) = (owner.to_string(), conversation.to_string());
        let policy = Policy::read(&mut tx, &owner, &id).await?;
        let enrollment = enrollment_time(&mut tx, &owner, &id).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(Policy::view(policy, conversation.clone(), enrollment))
    }

    /// The enrollment field on the policy route controls the opt-out. Only
    /// apply can add a new enrollment through Task Center.
    pub async fn update_task_center_enrollment_policy(
        &self,
        credential: &str,
        owner: &OwnerId,
        request: &EnrollmentPolicyUpdate,
    ) -> Result<EnrollmentPolicy> {
        let mut tx = self
            .ledger_session_scope(credential, owner, true, true)
            .await?;
        crate::conversation_resources::owned(&mut tx, owner, &request.conversation).await?;
        let (owner, id) = (owner.to_string(), request.conversation.to_string());
        let enrollment = enrollment_time(&mut tx, &owner, &id).await?;
        let previous = Policy::read(&mut tx, &owner, &id).await?;
        let mut policy = previous.clone().unwrap_or_default();
        let opted_out = request.enrolled.map_or(policy.opted_out, |on| !on);
        if policy.opted_out != opted_out {
            policy.opted_out = opted_out;
            policy.binding_floor = watermark(&mut tx, &owner, &id).await?;
        }
        if let Some(mode) = request.footer_mode {
            policy.footer_mode = match mode {
                FooterMode::Compact => "compact",
                FooterMode::Off => "off",
            }
            .into();
        }
        let mut view = previous.clone();
        if policy != previous.unwrap_or_default() {
            policy.revise(now_ms());
            policy.write(&mut tx, &owner, &id).await?;
            view = Some(policy);
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Policy::view(view, request.conversation.clone(), enrollment))
    }
}
