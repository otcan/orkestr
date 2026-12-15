use crate::sidebar_visibility::UNLISTED_CONVERSATIONS;

/// All owner-global reads begin with the very same native sidebar exclusion.
pub(in crate::ledger) fn visible(select: &str) -> String {
    visible_where(select, "")
}

fn visible_where(select: &str, filter: &str) -> String {
    format!(
        "{UNLISTED_CONVERSATIONS},
         visible AS (
            SELECT d.conversation_id,d.name,d.row_sequence FROM conversation_directory d
            WHERE d.owner_id=?1 AND d.conversation_id NOT IN (SELECT id FROM unlisted)
            {filter}
         )
         {select}"
    )
}

pub(super) fn goal_less_threads(select: &str) -> String {
    let enrolled = goal_enrollment("d");
    visible_where(
        select,
        &format!(
            "AND {enrolled} AND NOT EXISTS(SELECT 1 FROM ledger_goals g
            WHERE g.owner_id=d.owner_id AND g.conversation_id=d.conversation_id)"
        ),
    )
}

pub(super) fn goal_threads(select: &str) -> String {
    visible(&format!(
        ", goal_threads AS MATERIALIZED (
            SELECT v.*, EXISTS(
                SELECT 1 FROM ledger_goals g
                WHERE g.owner_id=?1 AND g.conversation_id=v.conversation_id
            ) AS has_goal, EXISTS(
                SELECT 1 FROM ledger_goals g JOIN ledger_goal_proposals p ON p.goal_id=g.id
                JOIN ledger_requests r ON r.id=p.request_id
                WHERE g.owner_id=?1 AND g.conversation_id=v.conversation_id
                AND r.owner_id=g.owner_id AND r.conversation_id=g.conversation_id
                AND r.state='open' AND (r.expires_ms IS NULL OR r.expires_ms>?3)
            ) AS needs_decision
            FROM visible v
            WHERE ?2='' OR instr(lower(v.name),lower(?2))>0 OR EXISTS(
                SELECT 1 FROM ledger_goals g WHERE g.owner_id=?1
                AND g.conversation_id=v.conversation_id
                AND instr(lower(json_extract(g.state,'$.title')),lower(?2))>0)
         ) {select}"
    ))
}

pub(in crate::ledger) fn goal_enrollment(row: &str) -> String {
    let participating = super::super::enrollment::PARTICIPATING;
    format!(
        "EXISTS(SELECT 1 FROM ledger_enrollments n WHERE n.owner_id={row}.owner_id
         AND n.conversation_id={row}.conversation_id AND {participating})"
    )
}

/// The expiry boundary is the response handler's boundary. A task and the
/// badge use the same captured clock, independent of any expiry sweep.
const UNEXPIRED: &str = "(r.expires_ms IS NULL OR r.expires_ms > ?2)";
const SAME_TASK: &str =
    "r.task_id=t.id AND r.owner_id=t.owner_id AND r.conversation_id=t.conversation_id";
const HAS_RESULT: &str = "(nullif(trim(r.context),'') IS NOT NULL OR t.checkpoint IS NOT NULL)";

// Use task-keyed indexes for correlated checks. SQLite otherwise sometimes
// prefers owner/conversation/state and rescans the thread's history per task.
fn task_columns() -> String {
    format!("t.id,t.number,t.conversation_id,t.revision,t.priority,t.deadline_ms,t.updated_ms,
          t.lifecycle,t.control='paused' AS paused,
          coalesce(json_array_length(t.completion,'$.evidence'),0)>0 AS has_completion,
          EXISTS(SELECT 1 FROM ledger_requests r INDEXED BY ledger_requests_by_task WHERE {SAME_TASK} AND r.state='open' AND {UNEXPIRED}
              AND r.kind<>'review') AS ordinary_request,
          EXISTS(SELECT 1 FROM ledger_requests r INDEXED BY ledger_requests_by_task WHERE {SAME_TASK} AND r.state='open' AND {UNEXPIRED}
              AND r.kind='review' AND {HAS_RESULT}) AS review_with_result,
          EXISTS(SELECT 1 FROM ledger_requests r INDEXED BY ledger_requests_by_task WHERE {SAME_TASK} AND r.state='open' AND {UNEXPIRED}
              AND r.kind='review' AND NOT {HAS_RESULT}) AS review_without_result,
          EXISTS(SELECT 1 FROM ledger_requests r INDEXED BY ledger_requests_by_task WHERE {SAME_TASK} AND r.state='response_received'
              AND {UNEXPIRED}) AS validating_answer,
          (SELECT p.id FROM ledger_task_runs l
              JOIN production_runs p ON p.id=l.run_id AND p.owner_id=l.owner_id
              WHERE l.task_id=t.id AND l.owner_id=t.owner_id AND p.conversation_id=t.conversation_id
              AND p.state IN ('starting','running')
              ORDER BY l.linked_ms DESC,l.rowid DESC LIMIT 1) AS active_run_id,
          (SELECT p.state FROM ledger_task_runs l
              LEFT JOIN production_runs p ON p.id=l.run_id AND p.owner_id=l.owner_id
              WHERE l.task_id=t.id AND l.owner_id=t.owner_id
              ORDER BY l.linked_ms DESC,l.rowid DESC LIMIT 1) AS latest_run,
          (EXISTS(SELECT 1 FROM ledger_continuations c WHERE c.task_id=t.id AND c.owner_id=t.owner_id
              AND c.state IN ('pending','queued','carried'))
          OR EXISTS(SELECT 1 FROM ledger_system_continuations s INDEXED BY ledger_system_one_scheduled WHERE s.task_id=t.id AND s.owner_id=t.owner_id
              AND s.state='scheduled' AND s.cause='dependency_satisfied' AND s.deferral IS NULL)) AS queued,
          (SELECT c.hold FROM ledger_continuations c INDEXED BY ledger_continuations_by_task WHERE c.task_id=t.id AND c.owner_id=t.owner_id
              AND c.state='held' ORDER BY c.updated_ms DESC,c.rowid DESC LIMIT 1) AS hold,
          (SELECT s.deferral FROM ledger_system_continuations s INDEXED BY ledger_system_one_scheduled
              WHERE s.task_id=t.id AND s.owner_id=t.owner_id AND s.state='scheduled' AND s.deferral IS NOT NULL
              ORDER BY s.updated_ms DESC,s.rowid DESC LIMIT 1) AS system_deferral,
          (EXISTS(SELECT 1 FROM ledger_dependencies w WHERE w.task_id=t.id AND w.owner_id=t.owner_id
              AND w.state='waiting') OR EXISTS(SELECT 1 FROM ledger_work_fields f
                WHERE f.owner_id=t.owner_id AND f.task_id=t.id AND
                  (json_array_length(f.fields,'$.blockers')>0 OR (json_extract(f.fields,'$.wait.kind')='conditions'
                  AND json_array_length(f.fields,'$.wait.conditions')>0)))) AS dependency,
          (SELECT CASE WHEN d.status='unreconciled' THEN 'unreconciled'
              WHEN d.status='recorded' AND d.mutation_count=d.recorded_mutation_count THEN (
                  SELECT json_extract(j.value,'$.state') FROM json_each(d.record,'$.tasks') j
                  WHERE json_extract(j.value,'$.task_id')=t.id
                    AND json_extract(j.value,'$.expected_revision')=t.revision LIMIT 1)
              ELSE NULL END
           FROM ledger_turn_affected_tasks a JOIN ledger_turn_dispositions d ON d.run_id=a.run_id
           WHERE a.task_id=t.id AND d.owner_id=t.owner_id
           ORDER BY d.created_ms DESC,d.rowid DESC LIMIT 1) AS work_disposition")
}

pub(super) fn task_by_id() -> String {
    format!(
        "SELECT {} FROM ledger_tasks t WHERE t.owner_id=?1 AND t.id=?3",
        task_columns()
    )
}

/// The conversation has already passed the directory visibility check in this read.
pub(super) fn task_scan(scoped: bool) -> String {
    let columns = task_columns();
    if scoped {
        format!(
            "SELECT {columns} FROM ledger_tasks t
                 WHERE t.owner_id=?1 AND t.conversation_id=?5 AND t.number>?3
                 ORDER BY t.number LIMIT ?4"
        )
    } else {
        visible(&format!(
            "SELECT {columns} FROM ledger_tasks t WHERE t.owner_id=?1 AND t.number>?3
                          AND t.conversation_id IN (SELECT conversation_id FROM visible)
                          ORDER BY t.number LIMIT ?4"
        ))
    }
}

pub(super) const OWNER_EVENT: &str =
    "SELECT coalesce(max(sequence),0) FROM ledger_events WHERE owner_id=?1";

pub(super) fn task_count() -> String {
    visible(
        "SELECT count(*) FROM ledger_tasks t WHERE t.owner_id=?1
        AND ((?2 IS NOT NULL AND t.conversation_id=?2)
          OR (?2 IS NULL AND t.conversation_id IN (SELECT conversation_id FROM visible)))",
    )
}

// Select the page before deriving task facts. Bitwise complement reverses the
// integer keys without overflowing at the ends of SQLite's integer range.
const TASK_ORDER: &str =
    "~t.priority,(t.deadline_ms IS NULL),coalesce(t.deadline_ms,0),~t.updated_ms,~t.number";

pub(super) fn task_page() -> String {
    let columns = task_columns();
    visible(&format!(
        ", candidates AS MATERIALIZED (
        SELECT t.id FROM ledger_tasks t WHERE t.owner_id=?1
          AND ((?3 IS NOT NULL AND t.conversation_id=?3)
            OR (?3 IS NULL AND t.conversation_id IN (SELECT conversation_id FROM visible)))
          AND (?4 IS NULL OR ({TASK_ORDER})>(~?4,?5,?6,~?7,~?8))
        ORDER BY {TASK_ORDER} LIMIT ?9
    ) SELECT {columns} FROM candidates k JOIN ledger_tasks t ON t.id=k.id ORDER BY {TASK_ORDER}"
    ))
}

const TASK_ACTIVITY: &str = "coalesce(json_extract(t.completion,'$.completed_ms'),(
    SELECT e.occurred_ms FROM ledger_events e WHERE e.entity_id=t.id AND e.owner_id=t.owner_id
      AND e.entity='task' AND e.event='task.checkpointed'
    ORDER BY e.sequence DESC LIMIT 1
))";

pub(super) fn latest_activity() -> String {
    format!(
        "SELECT t.id,{TASK_ACTIVITY} AS activity FROM ledger_tasks t
        WHERE t.owner_id=?1 AND t.conversation_id=?2
        ORDER BY activity DESC,t.number DESC LIMIT 1"
    )
}

const WAITING_DEPENDENCY: &str =
    "(SELECT w.description FROM ledger_dependencies w WHERE w.task_id=t.id AND w.owner_id=t.owner_id
      AND w.state='waiting' ORDER BY w.updated_ms DESC,w.rowid DESC LIMIT 1)";

pub(super) fn open_task_facts() -> String {
    format!(
        "SELECT {},{WAITING_DEPENDENCY} AS dependency_description,w.fields AS work_fields
         FROM ledger_tasks t LEFT JOIN ledger_work_fields w ON w.owner_id=t.owner_id AND w.task_id=t.id
         WHERE t.owner_id=?1 AND t.conversation_id=?3
         AND t.lifecycle IN ('planned','active')",
        task_columns()
    )
}

pub(super) fn card_count() -> String {
    format!(
        "SELECT count(*) FROM ledger_requests r WHERE r.owner_id=?1 AND r.conversation_id=?3
             AND r.state='open' AND {UNEXPIRED}"
    )
}

pub(super) fn request_scan() -> String {
    visible(&format!(
        "SELECT r.number,r.revision,r.state,NOT {UNEXPIRED} AS expired
         FROM ledger_requests r
         WHERE r.owner_id=?1 AND r.number>?3 AND r.state IN ('open','response_received')
            AND r.conversation_id IN (SELECT conversation_id FROM visible)
         ORDER BY r.number LIMIT ?4"
    ))
}

pub(super) fn task_requests() -> String {
    format!(
        "SELECT r.id,r.question,r.after_answer
         FROM ledger_requests r
         WHERE r.owner_id=?1 AND r.task_id=?3 AND r.conversation_id=?4
            AND r.state='open' AND {UNEXPIRED}
         ORDER BY (r.kind='review'),
            (r.kind='review' AND nullif(trim(r.context),'') IS NOT NULL) DESC,
            r.blocking DESC,r.number LIMIT ?5"
    )
}

pub(super) fn task_details() -> String {
    format!("SELECT t.title,t.outcome,t.acceptance,t.next_step,t.completion,d.name AS conversation_title,
        {TASK_ACTIVITY} AS last_progress_ms,
        {WAITING_DEPENDENCY} AS dependency,
        (SELECT w.until_ms FROM ledger_dependencies w WHERE w.task_id=t.id AND w.owner_id=t.owner_id
            AND w.kind='scheduled_time' AND w.state='waiting') AS next_check_ms,
        (SELECT w.evidence FROM ledger_dependencies w WHERE w.task_id=t.id AND w.owner_id=t.owner_id
            AND w.state='satisfied' AND w.evidence IS NOT NULL
            ORDER BY w.satisfied_ms DESC,w.rowid DESC LIMIT 1) AS dependency_evidence
     FROM ledger_tasks t JOIN conversation_directory d ON d.owner_id=t.owner_id
        AND d.conversation_id=t.conversation_id WHERE t.owner_id=?1 AND t.id=?2")
}

fn directory_rows(source: &str, position: &str) -> String {
    let unassigned = super::super::unassigned_work::projection_sql("v.conversation_id", "1");
    format!("SELECT v.conversation_id,v.name,{position} AS row_sequence,
        n.conversation_id IS NOT NULL AND coalesce(p.opted_out,0)=0 AS enrolled,
        coalesce(p.source, CASE WHEN n.conversation_id IS NOT NULL THEN 'manual' END) AS enrollment_source,
        CASE WHEN r.enabled=1 THEN 'restricted' WHEN p.opted_out=1 THEN 'opted out' END AS excluded_reason,
        p.revision AS policy_revision,
        CASE WHEN n.conversation_id IS NOT NULL AND coalesce(p.opted_out,0)=0
          AND coalesce(r.enabled,0)=0 THEN ({unassigned}) END AS unassigned_work
     FROM {source} v
     LEFT JOIN ledger_enrollments n ON n.owner_id=?1 AND n.conversation_id=v.conversation_id
     LEFT JOIN ledger_enrollment_policy p ON p.owner_id=?1 AND p.conversation_id=v.conversation_id
     LEFT JOIN restricted_threads r ON r.owner_id=?1 AND r.conversation_id=v.conversation_id")
}

pub(super) fn directory() -> String {
    let rows = directory_rows("visible", "v.row_sequence");
    format!("{rows} WHERE v.row_sequence>?2 ORDER BY v.row_sequence LIMIT ?3")
}

pub(super) fn goal_directory() -> String {
    // Urgent threads occupy the nonpositive keys, in directory order.
    let rows = directory_rows("ranked", "v.sort_key");
    goal_threads(&format!(
        ", ranked AS (
            SELECT *, CASE WHEN needs_decision THEN row_sequence-9223372036854775807
                           ELSE row_sequence END AS sort_key FROM goal_threads
        ) {rows} WHERE CASE ?4 WHEN 'with_goals' THEN v.has_goal
                    WHEN 'decision_needed' THEN v.needs_decision
                    WHEN 'no_goal_yet' THEN NOT v.has_goal ELSE 1 END
          AND (?5 IS NULL OR v.sort_key>?5)
         ORDER BY v.sort_key LIMIT ?6"
    ))
}

pub(super) fn blockers() -> String {
    format!(
        "SELECT label FROM (
            SELECT r.question AS label,0 AS priority,r.number AS position FROM ledger_requests r
                WHERE r.owner_id=?1 AND r.conversation_id=?3 AND r.state='open' AND {UNEXPIRED}
                  AND NOT EXISTS (SELECT 1 FROM ledger_goal_proposals p WHERE p.request_id=r.id)
            UNION ALL
            SELECT w.description,1,w.rowid FROM ledger_tasks t JOIN ledger_dependencies w
                ON w.task_id=t.id AND w.owner_id=t.owner_id
                WHERE t.owner_id=?1 AND t.conversation_id=?3 AND w.state='waiting'
                    AND t.lifecycle IN ('active','planned')
         ) GROUP BY label ORDER BY min(priority),min(position),label LIMIT ?4"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::tests_task_center::seed_tasks;
    use crate::production_runtime::ledger_fixture::LedgerCase;
    use orkestr_v2_contracts::task_center::{TaskListQuery, ThreadListQuery};
    use std::time::Instant;

    #[tokio::test]
    async fn task_center_page_plans_at_143_conversations() {
        let case = LedgerCase::new().await;
        let (store, browser, owner) = (case.store(), case.browser(), case.owner());
        for index in 0..142 {
            let conversation = case
                .conversation(&format!("Synthetic-planning-{index}"))
                .await;
            seed_tasks(&case, &conversation, 1 + index * 32, (index + 1) * 32).await;
        }
        let plan: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(&format!("EXPLAIN QUERY PLAN {OWNER_EVENT}"))
                .bind(owner.to_string())
                .fetch_all(&store.pool)
                .await
                .unwrap();
        assert!(
            plan.iter().any(|row| row
                .3
                .contains("SEARCH ledger_events USING COVERING INDEX ledger_events_by_owner")),
            "{plan:?}"
        );
        let page_plan: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(&format!("EXPLAIN QUERY PLAN {}", task_page()))
                .bind(owner.to_string())
                .bind(100)
                .bind(None::<String>)
                .bind(None::<i64>)
                .bind(None::<bool>)
                .bind(None::<i64>)
                .bind(None::<i64>)
                .bind(None::<i64>)
                .bind(3)
                .fetch_all(&store.pool)
                .await
                .unwrap();
        assert!(
            page_plan
                .iter()
                .any(|row| row.3.contains("MATERIALIZE candidates")),
            "{page_plan:?}"
        );
        let start = Instant::now();
        let tasks = store
            .task_center_tasks(
                browser,
                owner,
                &TaskListQuery {
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let task_time = start.elapsed();
        let start = Instant::now();
        let threads = store
            .task_center_threads(
                browser,
                owner,
                &ThreadListQuery {
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        eprintln!(
            "Task Center seeded read timings: tasks={task_time:?}, threads={:?}",
            start.elapsed()
        );
        assert_eq!((tasks.total, tasks.rows.len()), (4_544, 2));
        assert_eq!((threads.total, threads.rows.len()), (143, 2));
        assert_eq!(tasks.rows[0].task_number, 4_544);
        assert!(tasks.next_cursor.is_some() && threads.next_cursor.is_some());
        case.finish().await;
    }
}
