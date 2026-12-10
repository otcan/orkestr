use super::{page::Page, snapshot, sql, tasks, unavailable, Conn, ResourceError, Result};
use orkestr_v2_contracts::{
    ledger::LedgerTaskId,
    task_center::{
        GoalThreadFilter, TaskCenterProgress, TaskCenterState, ThreadListPage, ThreadListQuery,
        ThreadSummary,
    },
};
use std::collections::BTreeSet;
use uuid::Uuid;

const BLOCKER_LIMIT: usize = 4;

struct Thread {
    summary: ThreadSummary,
    objective: Option<(tasks::Key, String)>,
    blockers: BTreeSet<&'static str>,
}

pub(super) async fn list(
    c: &mut Conn,
    owner: &str,
    now: i64,
    query: &ThreadListQuery,
) -> Result<ThreadListPage> {
    let search = query.search.as_deref().unwrap_or("").trim();
    if search.len() > 200 || search.contains('\0') {
        return Err(ResourceError::Invalid);
    }
    let grouped = query.goals.is_some() || !search.is_empty();
    let (visible, scope): (fn(&str) -> String, String) = if grouped {
        (
            sql::goal_threads,
            format!("goal-threads:{:?}:{search}", query.goals),
        )
    } else if query.without_goals == Some(true) {
        (sql::goal_less_threads, "threads:without-goals:v1".into())
    } else {
        (sql::visible, "threads:directory:v1".into())
    };
    let filter = match query.goals.unwrap_or_default() {
        GoalThreadFilter::All => "all",
        GoalThreadFilter::WithGoals => "with_goals",
        GoalThreadFilter::DecisionNeeded => "decision_needed",
        GoalThreadFilter::NoGoalYet => "no_goal_yet",
    };
    let mut page = Page::<i64>::new(query.limit, query.cursor.as_deref(), owner, &scope)?;
    if page.after.is_some_and(|after| after <= 0) {
        return Err(super::page::STALE);
    }
    let count_sql = visible("SELECT count(*) FROM visible");
    let count = sqlx::query_scalar(&count_sql).bind(owner);
    let count = if grouped {
        count.bind(0).bind(0).bind(search).bind(filter).bind(now)
    } else {
        count
    };
    let total: i64 = count.fetch_one(&mut *c).await.map_err(unavailable)?;
    let directory_sql = visible(sql::DIRECTORY);
    let scan = sqlx::query_as(&directory_sql)
        .bind(owner)
        .bind(page.after.unwrap_or_default())
        .bind(page.candidates() as i64);
    let scan = if grouped {
        scan.bind(search).bind(filter).bind(now)
    } else {
        scan
    };
    let candidates: Vec<snapshot::Directory> =
        scan.fetch_all(&mut *c).await.map_err(unavailable)?;
    let mut rows = Vec::new();
    let mut last = None;
    let mut next_cursor = None;
    for directory in candidates {
        if rows.len() == page.candidates() - 1 {
            next_cursor = last.map(|last| page.next(last));
            break;
        }
        let ordinal = directory.row_sequence;
        let row = project(c, owner, now, directory, grouped).await?;
        if !page.fits(rows.len(), &row)? {
            next_cursor = last.map(|last| page.next(last));
            break;
        }
        rows.push(row);
        last = Some(ordinal);
    }
    Ok(ThreadListPage {
        rows,
        total: total as u64,
        truncated: next_cursor.is_some(),
        next_cursor,
    })
}

async fn project(
    c: &mut Conn,
    owner: &str,
    now: i64,
    row: snapshot::Directory,
    goals_only: bool,
) -> Result<ThreadSummary> {
    let mut thread = Thread {
        summary: ThreadSummary {
            conversation: row.conversation()?,
            counters: snapshot::exact_counters(),
            objective: None,
            blockers: Vec::new(),
            latest_progress: None,
            enrolled: row.enrolled,
            enrollment_source: row.enrollment_source.clone(),
            excluded_reason: row.excluded_reason.clone(),
            goals_enabled: false,
            goals: Vec::new(),
        },
        objective: None,
        blockers: BTreeSet::new(),
    };
    if goals_only {
        return with_goals(c, owner, now, thread.summary).await;
    }
    snapshot::walk_tasks(c, owner, now, Some(&row.conversation_id), |task, status| {
        snapshot::count_task(&mut thread.summary.counters, status.state);
        if matches!(
            status.state,
            TaskCenterState::Waiting | TaskCenterState::Stalled
        ) {
            thread.blockers.extend(status.reason);
        }
        if matches!(task.facts.lifecycle.as_str(), "active" | "planned") {
            let key = tasks::Key::from(&task);
            if thread
                .objective
                .as_ref()
                .is_none_or(|(best, _)| key < *best)
            {
                thread.objective = Some((key, task.id));
            }
        }
    })
    .await?;
    let mut summary = thread.summary;
    let cards: i64 = sqlx::query_scalar(&sql::card_count())
        .bind(owner)
        .bind(now)
        .bind(&row.conversation_id)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    summary.counters.needs_you = cards as u64;
    if let Some((_, id)) = thread.objective {
        summary.objective =
            sqlx::query_scalar("SELECT outcome FROM ledger_tasks WHERE owner_id=?1 AND id=?2")
                .bind(owner)
                .bind(id)
                .fetch_optional(&mut *c)
                .await
                .map_err(unavailable)?;
    }
    let latest: Option<(String, Option<i64>)> = sqlx::query_as(&sql::latest_activity())
        .bind(owner)
        .bind(&row.conversation_id)
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?;
    if let Some((task, Some(occurred_ms))) = latest {
        summary.latest_progress = Some(TaskCenterProgress {
            occurred_ms,
            task_id: LedgerTaskId(Uuid::parse_str(&task).map_err(unavailable)?),
        });
    }
    if summary.counters.total > 0 || summary.counters.needs_you > 0 {
        summary.blockers = sqlx::query_scalar(&sql::blockers())
            .bind(owner)
            .bind(now)
            .bind(summary.conversation.id.to_string())
            .bind(BLOCKER_LIMIT as i64)
            .fetch_all(&mut *c)
            .await
            .map_err(unavailable)?;
        for blocker in thread.blockers {
            if summary.blockers.len() == BLOCKER_LIMIT {
                break;
            }
            if !summary.blockers.iter().any(|known| known == blocker) {
                summary.blockers.push(blocker.into());
            }
        }
    }
    with_goals(c, owner, now, summary).await
}

async fn with_goals(
    c: &mut Conn,
    owner: &str,
    now: i64,
    mut summary: ThreadSummary,
) -> Result<ThreadSummary> {
    let goals =
        super::super::goals::list(c, owner, &summary.conversation.id.to_string(), now).await?;
    summary.goals_enabled = goals.goals_enabled;
    summary.goals = goals.goals;
    Ok(summary)
}
