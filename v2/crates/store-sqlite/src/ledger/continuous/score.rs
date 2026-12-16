use super::*;
use crate::ledger::system_limits::{insert_system_request, SystemRequest};

const UNKNOWN: &str = "continuous_result_unknown";

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Score {
    pub outcome: IterationOutcome,
    pub audit: IterationAudit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_outcome_change: Option<bool>,
    pub no_progress_passes: u8,
    pub unchanged: bool,
    pub command_digest: Option<String>,
    pub owner_continue_after: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternate_action: Option<String>,
    #[serde(default)]
    rerouted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attempted_priorities: Vec<String>,
}

impl Score {
    pub fn decode(value: &str) -> Result<Self> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Audited(Score),
            Legacy(IterationOutcome),
        }
        Ok(match serde_json::from_str(value).map_err(unavailable)? {
            Stored::Audited(score) => score,
            Stored::Legacy(outcome) => Self {
                outcome,
                audit: IterationAudit::default(),
                verified_outcome_change: None,
                no_progress_passes: 0,
                unchanged: false,
                command_digest: None,
                owner_continue_after: None,
                alternate_action: None,
                rerouted: false,
                attempted_priorities: Vec::new(),
            },
        })
    }

    pub fn automatic_alternate(&self) -> Option<&str> {
        self.alternate_action.as_deref().filter(|_| self.rerouted)
    }

    pub fn status(&self) -> &'static str {
        match (self.audit.kind, self.no_progress_passes) {
            (IterationKind::OutcomeDelta, 0) if self.verified_outcome_change == Some(true) => {
                "Outcome changed"
            }
            (IterationKind::OutcomeDelta, _) => "Outcome reported",
            (IterationKind::ActionChanged, 0) => "Action changed",
            (IterationKind::Unknown, _) => "Unknown",
            (IterationKind::Measurement, _) => "Measurement only",
            _ => "No verified change",
        }
    }
}

pub(super) async fn evaluate(
    c: &mut Conn,
    log: &Log<'_>,
    goal: &str,
    policy: &Scope,
    outcome: IterationOutcome,
    audit: &IterationAudit,
    evidence: Uuid,
) -> Result<Score> {
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT outcome FROM ledger_goal_iterations WHERE owner_id=? AND goal_id=? AND policy_revision=?
         ORDER BY rowid DESC LIMIT 1",
    ).bind(log.owner).bind(goal).bind(policy.revision).fetch_optional(&mut *c).await.map_err(unavailable)?;
    let previous = previous.as_deref().map(Score::decode).transpose()?;
    let old_metric = previous
        .as_ref()
        .and_then(|row| row.audit.outcome_metric.as_ref());
    let old_priorities = previous
        .as_ref()
        .and_then(|row| row.audit.priorities.as_ref());
    let metric = audit
        .outcome_metric
        .as_ref()
        .filter(|_| audit.kind != IterationKind::Unknown)
        .map(|value| value.trim().to_owned());
    let priorities = audit
        .priorities
        .as_ref()
        .filter(|_| audit.kind != IterationKind::Unknown)
        .map(|items| {
            items
                .iter()
                .map(|item| item.trim().to_owned())
                .collect::<Vec<_>>()
        });
    let unchanged = old_metric.is_some()
        && old_priorities.is_some()
        && metric.as_ref().or(old_metric) == old_metric
        && priorities.as_ref().or(old_priorities) == old_priorities;
    let progress = match audit.kind {
        IterationKind::ActionChanged
            if audit
                .attempted_action
                .as_deref()
                .zip(
                    previous
                        .as_ref()
                        .and_then(|row| row.audit.attempted_action.as_deref()),
                )
                .is_some_and(|(action, previous)| !same_action(action, previous)) =>
        {
            // A new plan is not performed work. The iteration evidence path
            // already checked scope, freshness and duplicate fingerprints.
            // A recorded attempt without a progress mark cannot reset this.
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM ledger_progress_marks
                 WHERE owner_id=? AND subject_kind='task' AND subject_id=?
                   AND evidence_id=?)",
            )
            .bind(log.owner)
            .bind(&policy.task_id)
            .bind(evidence.to_string())
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?
        }
        IterationKind::OutcomeDelta
            if metric
                .as_ref()
                .is_some_and(|value| Some(value) != old_metric) =>
        {
            // Policy edits reset the comparison, but cannot make old evidence fresh.
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM ledger_progress_marks p
                 WHERE p.owner_id=?1 AND p.conversation_id=?2
                   AND p.subject_kind='task' AND p.subject_id=?3 AND p.evidence_id=?4
                   AND p.verified=1 AND p.kind IN ('deliverable','blocker_resolution')
                   AND p.occurred_ms>coalesce((
                     SELECT previous.recorded_ms FROM ledger_goal_iterations previous
                     WHERE previous.owner_id=?1 AND previous.conversation_id=?2
                       AND previous.task_id=?3 AND previous.goal_id=?5
                     ORDER BY previous.rowid DESC LIMIT 1
                   ),0)
                   AND NOT EXISTS(SELECT 1 FROM ledger_goal_iterations credited
                     WHERE credited.owner_id=?1 AND credited.goal_id=?5 AND credited.evidence_id=?4))",
            )
            .bind(log.owner)
            .bind(&policy.conversation_id)
            .bind(&policy.task_id)
            .bind(evidence.to_string())
            .bind(goal)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?
        }
        _ => false,
    };
    let priorities = priorities.or_else(|| old_priorities.cloned());
    let attempted_action = audit
        .attempted_action
        .as_ref()
        .map(|value| value.trim().to_owned());
    let mut attempted_priorities = Vec::new();
    if let Some(priorities) = &priorities {
        let previously_tried = |action: &str| {
            previous.as_ref().is_some_and(|row| {
                row.audit
                    .attempted_action
                    .as_ref()
                    .is_some_and(|old| same_action(action, old))
                    || row
                        .attempted_priorities
                        .iter()
                        .any(|old| same_action(action, old))
            })
        };
        attempted_priorities.extend(
            priorities
                .iter()
                .filter(|action| {
                    attempted_action
                        .as_ref()
                        .is_some_and(|current| same_action(action, current))
                        || !progress && previously_tried(action)
                })
                .cloned(),
        );
    }
    let no_progress_passes = if progress {
        0
    } else {
        previous
            .as_ref()
            .filter(|row| !row.rerouted)
            .map_or(1, |row| row.no_progress_passes.saturating_add(1).min(2))
    };
    let mut alternate_action = None;
    if let (2, Some(priorities), Some(_), Some(_)) = (
        no_progress_passes,
        &priorities,
        &attempted_action,
        previous
            .as_ref()
            .and_then(|row| row.audit.attempted_action.as_ref()),
    ) {
        let gates = actions::gates(c, log.owner, goal, &policy.task_id).await?;
        let decisions = actions::owner_decisions(c, log.owner, goal, &policy.task_id).await?;
        alternate_action = priorities
            .iter()
            .filter_map(|action| {
                let authority = audit.authority(action)?;
                (!attempted_priorities
                    .iter()
                    .any(|tried| same_action(action, tried))
                    && !decisions.iter().any(|(asked, state)| {
                        matches!(state.as_str(), "satisfied" | "declined")
                            && same_action(action, asked)
                    })
                    && !gates.iter().any(|gate| gate.blocks(action)))
                .then_some((action, authority))
            })
            .min_by_key(|(_, authority)| authority.decision().is_some())
            .map(|(action, _)| action.clone());
    }
    Ok(Score {
        outcome,
        verified_outcome_change: (audit.kind != IterationKind::Unknown)
            .then_some(audit.kind == IterationKind::OutcomeDelta && progress),
        audit: IterationAudit {
            kind: audit.kind,
            outcome_metric: metric.or_else(|| old_metric.cloned()),
            priorities,
            attempted_action,
            action_authority: audit.action_authority.clone(),
        },
        no_progress_passes,
        unchanged,
        command_digest: None,
        owner_continue_after: None,
        alternate_action,
        rerouted: false,
        attempted_priorities,
    })
}

pub(super) async fn stop(
    c: &mut Conn,
    log: &Log<'_>,
    task: &LedgerTask,
    evidence: Uuid,
    score: &mut Score,
    already_held: bool,
) -> Result<(Option<LedgerRequest>, Option<&'static str>)> {
    if already_held {
        return Ok((None, Some(UNKNOWN)));
    }
    if score.no_progress_passes < 2 {
        return Ok((None, None));
    }
    let Some(action) = score.alternate_action.as_ref() else {
        return Ok((None, Some(CONTINUOUS_NO_PROGRESS)));
    };
    let Some(authority) = score.audit.authority(action) else {
        return Ok((None, Some(CONTINUOUS_NO_PROGRESS)));
    };
    let Some(category) = authority.decision() else {
        score.rerouted = true;
        return Ok((None, None));
    };
    let here = task.conversation_id.to_string();
    score.owner_continue_after = Some(
        sqlx::query_scalar("SELECT sequence FROM conversations WHERE owner_id=? AND id=?")
            .bind(log.owner)
            .bind(&here)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?,
    );
    let request_key = format!("{CONTINUOUS_NO_PROGRESS_REQUEST}{evidence}");
    let summary = if score.unchanged {
        "Same priorities twice, outcome unchanged."
    } else {
        "Two passes produced no verified outcome or action change."
    };
    let question = format!("{summary} Do you approve {category} for this next action? {action}");
    let action = ApprovalAction {
        digest: crate::digest(action),
        summary: action.clone(),
    };
    let after_answer =
        "Proceed only with the approved action, or plan from the owner’s revised direction.";
    let request = insert_system_request(
        c,
        log.owner,
        &here,
        Some(task.id),
        &SystemRequest {
            action: Some(&action),
            request_key: &request_key,
            question: &question,
            context: "Automatic follow-ups are paused for this standing task.",
            after_answer,
            blocking: true,
        },
        None,
        Some(log.command_id),
        log.now,
    )
    .await?;
    Ok((Some(request), Some(CONTINUOUS_NO_PROGRESS)))
}

pub(super) fn owner_decision(request: Option<&LedgerRequest>) -> Result<Option<String>> {
    request
        .map(|request| {
            serde_json::to_string(&IterationDecision::OwnerRequest {
                request_id: request.id,
            })
        })
        .transpose()
        .map_err(unavailable)
}

#[derive(sqlx::FromRow)]
pub(super) struct Hold {
    pub outcome: String,
    pub summary: String,
    pub question: Option<String>,
    request_id: String,
    revision: i64,
}

pub(super) async fn active_hold(
    c: &mut Conn,
    owner: &str,
    goal: &str,
    revision: i64,
) -> Result<Option<Hold>> {
    sqlx::query_as(
        "SELECT i.outcome,coalesce(p.summary,e.reason) AS summary,q.id AS request_id,q.revision,
          CASE WHEN q.state='open' THEN q.question END AS question
         FROM ledger_goal_iterations i JOIN ledger_evidence_refs e ON e.owner_id=i.owner_id AND e.id=i.evidence_id
         LEFT JOIN ledger_progress_marks p ON p.owner_id=i.owner_id AND p.evidence_id=i.evidence_id
         JOIN ledger_requests q ON q.owner_id=i.owner_id AND q.id=json_extract(i.decision,'$.request_id')
         WHERE i.owner_id=? AND i.goal_id=? AND i.policy_revision=? AND i.recovery_hold='continuous_no_progress'
           AND q.request_key LIKE 'continuous-no-progress:%' AND q.state IN ('open','response_received')
         ORDER BY i.rowid DESC LIMIT 1",
    ).bind(owner).bind(goal).bind(revision).fetch_optional(c).await.map_err(unavailable)
}

/// Bind only an authenticated owner's current input to the card. Ordinary
/// web replies to the card use the same canonical response path.
pub(super) async fn resume(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    here: &str,
    input: Uuid,
    hold: &Hold,
) -> Result<bool> {
    let Some(cut) = Score::decode(&hold.outcome)?.owner_continue_after else {
        return Ok(false);
    };
    let eligible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages m JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
         WHERE m.id=?1 AND m.owner_id=?2 AND m.conversation_id=?3 AND m.actor_kind='owner' AND m.sequence>?4
           AND NOT EXISTS(SELECT 1 FROM message_retries WHERE message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM owner_input_retirements WHERE message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=?2 AND conversation_id=?3
               AND blocking=1 AND state IN ('open','response_received') AND id<>?5))",
    ).bind(input.to_string()).bind(&ctx.owner).bind(here).bind(cut).bind(&hold.request_id)
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if !eligible {
        return Ok(false);
    }
    let found = super::super::source::owner_message(c, &ctx.owner, here, input).await?;
    let Some(reply) = super::super::source::task_input(c, input, &found)
        .await?
        .filter(|reply| {
            let words = reply.text.trim();
            super::super::respond::refuses_action(words)
                || words.to_ascii_lowercase().starts_with("instead:")
        })
    else {
        return Ok(false);
    };
    let caller = Caller::Owner {
        owner: ctx.caller.owner().clone(),
        channel: reply.channel,
        source_message: Some(input),
        binding: None,
    };
    let owner_ctx = Ctx {
        caller: &caller,
        owner: ctx.owner.clone(),
        command_id: ctx.command_id,
        now: ctx.now,
    };
    let receipt = super::super::respond::respond(
        c,
        &owner_ctx,
        super::super::respond::Answer {
            request: LedgerRequestId(hold.request_id.parse().map_err(unavailable)?),
            expected_revision: hold.revision,
            value: &ResponseValue::Text { text: reply.text },
            source: None,
            bound_message: None,
        },
    )
    .await?;
    Ok(receipt.applied)
}
