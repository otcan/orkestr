use super::*;
use crate::sidebar_visibility::UNLISTED_CONVERSATIONS;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use token::PlanToken;

const PLAN_MAX: usize = 500;
const ALREADY_ENROLLED: &str = "already enrolled";

/// Classification comes from the operator's private, owner-confirmed inventory.
#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EnrollmentClassification {
    Work { wave: u32 },
    Personal,
    Restricted,
}

#[derive(Default)]
pub struct EnrollmentRules {
    /// Missing or invalid pool data leaves every candidate ineligible.
    pub reserved: Option<BTreeSet<Uuid>>,
    pub classifications: BTreeMap<Uuid, EnrollmentClassification>,
}

impl EnrollmentRules {
    fn exclude(&self, fact: &Fact, wave: Option<u32>) -> &'static str {
        if self
            .reserved
            .as_ref()
            .is_some_and(|pool| pool.contains(&fact.id))
        {
            return "reserved train pool";
        }
        let classification = self.classifications.get(&fact.id);
        if fact.personal || matches!(classification, Some(EnrollmentClassification::Personal)) {
            return "owner personal chat";
        }
        if fact.unlisted {
            return "hidden or archived";
        }
        if fact.restricted || matches!(classification, Some(EnrollmentClassification::Restricted)) {
            return "restricted";
        }
        if fact.opted_out {
            return "opted out";
        }
        if fact.enrolled {
            return ALREADY_ENROLLED;
        }
        if self.reserved.as_ref().is_none_or(BTreeSet::is_empty) {
            return "reserved train pool unavailable";
        }
        match classification {
            Some(EnrollmentClassification::Work { wave: assigned }) if fact.title.is_some() => {
                match wave {
                    Some(wave) if wave != *assigned => "different wave",
                    _ => "",
                }
            }
            _ => "unclassified",
        }
    }
}

struct Fact {
    id: Uuid,
    title: Option<String>,
    personal: bool,
    unlisted: bool,
    restricted: bool,
    opted_out: bool,
    enrolled: bool,
}

impl Store {
    pub async fn task_center_enrollment_plan(
        &self,
        credential: &str,
        owner: &OwnerId,
        request: &EnrollmentPlanRequest,
        rules: &EnrollmentRules,
    ) -> Result<EnrollmentPlanResponse> {
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let mut plan = preview(&mut tx, owner, request, rules).await?;
        if !plan.truncated && plan.coverage.pending > 0 {
            let token = PlanToken::new(now_ms());
            plan.plan_token = Some(token.sign(owner, credential, request, &plan.items)?);
            plan.expires_ms = Some(token.expires_ms());
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(plan)
    }
}

pub(super) fn requested_ids(ids: &[ConversationId]) -> Result<BTreeSet<Uuid>> {
    let unique: BTreeSet<_> = ids.iter().map(|conversation| conversation.0).collect();
    if unique.len() != ids.len() || unique.len() > PLAN_MAX || unique.contains(&Uuid::nil()) {
        return Err(ResourceError::Invalid);
    }
    Ok(unique)
}

pub(super) async fn preview(
    c: &mut Conn,
    owner: &OwnerId,
    request: &EnrollmentPlanRequest,
    rules: &EnrollmentRules,
) -> Result<EnrollmentPlanResponse> {
    let requested = requested_ids(&request.conversations)?;
    let sql = format!(
        "{UNLISTED_CONVERSATIONS}
SELECT c.id, d.name, c.project_id IS NULL AND c.standalone=0,
       EXISTS(SELECT 1 FROM unlisted u WHERE u.id=c.id) OR EXISTS(
           SELECT 1 FROM whatsapp_chat_provisions p WHERE p.owner_id=?1 AND p.conversation_id=c.id AND p.archived=1),
       EXISTS(SELECT 1 FROM restricted_threads r WHERE r.owner_id=?1 AND r.conversation_id=c.id AND r.enabled=1),
       coalesce(p.opted_out,0), n.conversation_id IS NOT NULL
FROM conversations c
LEFT JOIN conversation_directory d ON d.owner_id=?1 AND d.conversation_id=c.id
LEFT JOIN ledger_enrollment_policy p ON p.owner_id=?1 AND p.conversation_id=c.id
LEFT JOIN ledger_enrollments n ON n.owner_id=?1 AND n.conversation_id=c.id
WHERE c.owner_id=?1 ORDER BY c.id"
    );
    let rows = sqlx::query_as::<_, (String, Option<String>, bool, bool, bool, bool, bool)>(&sql)
        .bind(owner.to_string())
        .fetch_all(c)
        .await
        .map_err(unavailable)?;
    let mut coverage = EnrollmentCoverage::default();
    let mut items = Vec::new();
    for (id, title, personal, unlisted, restricted, opted_out, enrolled) in rows {
        let id = Uuid::parse_str(&id).map_err(unavailable)?;
        if !requested.is_empty() && !requested.contains(&id) {
            continue;
        }
        let fact = Fact {
            id,
            title,
            personal,
            unlisted,
            restricted,
            opted_out,
            enrolled,
        };
        let reason = rules.exclude(&fact, request.wave);
        let action = match reason {
            "" => {
                coverage.pending += 1;
                EnrollmentPlanAction::Enroll
            }
            ALREADY_ENROLLED => {
                coverage.enrolled += 1;
                EnrollmentPlanAction::Skip
            }
            _ => {
                coverage.excluded += 1;
                EnrollmentPlanAction::Skip
            }
        };
        let can_show_title = action == EnrollmentPlanAction::Enroll
            || matches!(reason, ALREADY_ENROLLED | "different wave" | "opted out")
                && !fact.unlisted;
        if items.len() < PLAN_MAX {
            items.push(EnrollmentPlanItem {
                conversation: TaskCenterConversation {
                    id: ConversationId(id),
                    title: fact.title.filter(|_| can_show_title),
                },
                wave: match rules.classifications.get(&id) {
                    Some(EnrollmentClassification::Work { wave }) => Some(*wave),
                    _ => None,
                },
                action,
                reason: if reason.is_empty() {
                    "eligible work chat"
                } else {
                    reason
                }
                .into(),
            });
        }
    }
    let total = coverage.pending + coverage.enrolled + coverage.excluded;
    if !requested.is_empty() && total != requested.len() as u64 {
        return Err(ResourceError::NotFound);
    }
    Ok(EnrollmentPlanResponse {
        coverage,
        plan_token: None,
        expires_ms: None,
        truncated: total > items.len() as u64,
        items,
        total,
    })
}
