//! Owner readback of a completion that could not select one successor.
use super::*;

#[cfg(test)]
#[path = "disposition_tests.rs"]
mod tests;

const EVENT: &str = "task.goal_completion_disposition";
const NO_SUCCESSOR: &str = "no_matching_successor";
const AMBIGUOUS: &str = "multiple_matching_successors";

pub(in crate::ledger) async fn record(
    c: &mut Conn,
    log: &Log<'_>,
    conversation: &str,
    completion_event: i64,
    source: &TaskRef,
    finding: GoalCompletionFinding,
    recovered_completion_ms: Option<i64>,
) -> Result<()> {
    let task = source.id.to_string();
    let goal: Option<(String, i64)> = sqlx::query_as(
        "SELECT g.id,g.revision FROM ledger_task_goal_links l
         JOIN ledger_goals g ON g.id=l.goal_id AND g.owner_id=l.owner_id
         JOIN ledger_goal_settings settings ON settings.owner_id=g.owner_id
           AND settings.conversation_id=g.conversation_id
         WHERE l.owner_id=?1 AND g.conversation_id=?2 AND l.task_id=?3 AND l.set_by='owner'
           AND g.source_failure IS NULL AND json_extract(g.state,'$.status')='active'
           AND json_array_length(g.state,'$.blockers')=0
           AND (?4 IS NULL OR EXISTS(SELECT 1 FROM ledger_goal_events old
             WHERE old.owner_id=g.owner_id AND old.conversation_id=g.conversation_id
               AND old.goal_id=g.id AND old.goal_revision=g.revision AND old.occurred_ms<=?4))",
    )
    .bind(log.owner)
    .bind(conversation)
    .bind(&task)
    .bind(recovered_completion_ms)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let Some((goal, revision)) = goal else {
        return Ok(());
    };
    let reason = match finding {
        GoalCompletionFinding::NoMatchingSuccessor => NO_SUCCESSOR,
        GoalCompletionFinding::MultipleMatchingSuccessors => AMBIGUOUS,
    };
    // Keep the existing claim key intact so older runtimes still deduplicate
    // this completion after a rollback. This event only carries readback.
    let key = format!("t32:{completion_event}:goal:{goal}:{revision}:{reason}");
    Log {
        command_id: &key,
        ..*log
    }
    .append(c, conversation, "task", &task, source.revision, EVENT)
    .await
}

#[derive(sqlx::FromRow)]
struct Checked {
    task_id: String,
    task_number: i64,
    task_revision: i64,
    completion_event_sequence: i64,
    checked_ms: i64,
    reason: String,
}

/// The owner reads this only for the configured conversation. A lookup
/// failure leaves the optional evidence unavailable and preserves the goal.
pub(crate) async fn attach(c: &mut Conn, owner: &str, conversation: &str, goal: &mut LedgerGoal) {
    if goal.state.status == GoalStatus::Active
        && goal.source_failure.is_none()
        && goal.state.blockers.is_empty()
        && !matches!(goal.work_fields.wait, RecordedWait::Conditions { .. })
        && !matches!(goal.work_fields.next_check, AdvisoryCheck::Date { .. })
    {
        goal.completion_check = latest(c, owner, conversation, goal.id, goal.revision)
            .await
            .unwrap_or_default();
    }
}

async fn latest(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    goal: LedgerGoalId,
    goal_revision: i64,
) -> Result<Option<GoalCompletionCheck>> {
    let checked: Option<Checked> = sqlx::query_as(
        "WITH latest AS (
           SELECT t.id,t.number,t.revision,source.sequence,source.entity_revision,source.actor,
                  't32:'||source.sequence||':goal:'||l.goal_id||':'||?4||':' AS key
           FROM ledger_task_goal_links l INDEXED BY ledger_task_goal_links_by_goal
           CROSS JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=l.owner_id
           CROSS JOIN ledger_events source INDEXED BY ledger_events_by_entity ON source.owner_id=t.owner_id
             AND source.conversation_id=t.conversation_id AND source.entity_id=t.id
             AND source.entity='task' AND source.event='task.completed'
           WHERE l.owner_id=?1 AND t.conversation_id=?2 AND l.goal_id=?3
             AND l.set_by='owner' AND t.lifecycle='completed'
           ORDER BY source.sequence DESC LIMIT 1
         )
         SELECT latest.id AS task_id,latest.number AS task_number,latest.revision AS task_revision,
                latest.sequence AS completion_event_sequence,checked.occurred_ms AS checked_ms,
                substr(checked.command_id,length(latest.key)+1) AS reason
         FROM latest CROSS JOIN ledger_events checked INDEXED BY ledger_events_by_entity
           ON checked.owner_id=?1 AND checked.conversation_id=?2 AND checked.entity_id=latest.id
           AND checked.entity='task' AND checked.event=?5 AND checked.entity_revision=latest.revision
           AND checked.actor='system' AND checked.channel='system' AND checked.sequence>latest.sequence
         WHERE latest.actor='agent' AND latest.entity_revision=latest.revision
           AND checked.command_id IN (latest.key||?6,latest.key||?7)
         ORDER BY checked.sequence DESC LIMIT 1",
    )
    .bind(owner)
    .bind(conversation)
    .bind(goal.to_string())
    .bind(goal_revision)
    .bind(EVENT)
    .bind(NO_SUCCESSOR)
    .bind(AMBIGUOUS)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    checked
        .map(|row| {
            let finding = match row.reason.as_str() {
                NO_SUCCESSOR => GoalCompletionFinding::NoMatchingSuccessor,
                AMBIGUOUS => GoalCompletionFinding::MultipleMatchingSuccessors,
                _ => return Err(ResourceError::Unavailable),
            };
            Ok(GoalCompletionCheck {
                finding,
                task_id: LedgerTaskId(Uuid::parse_str(&row.task_id).map_err(unavailable)?),
                task_short_ref: task_ref(row.task_number),
                task_revision: row.task_revision,
                completion_event_sequence: row.completion_event_sequence,
                checked_ms: row.checked_ms,
            })
        })
        .transpose()
}
