use super::{page::Page, snapshot, sql, tasks, unavailable, Conn, Result};
use orkestr_v2_contracts::{
    ledger::LedgerTaskId,
    task_center::{
        TaskCenterProgress, TaskCenterState, ThreadListPage, ThreadListQuery, ThreadSummary,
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
    cuts: &str,
) -> Result<ThreadListPage> {
    let mut page = Page::<i64>::new(
        query.limit,
        query.cursor.as_deref(),
        owner,
        "threads:directory:v1",
    )?;
    if page.after.is_some_and(|after| after <= 0) {
        return Err(super::page::STALE);
    }
    let total: i64 = sqlx::query_scalar(&sql::visible("SELECT count(*) FROM visible"))
        .bind(owner)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    let candidates: Vec<snapshot::Directory> = sqlx::query_as(&sql::visible(sql::DIRECTORY))
        .bind(owner)
        .bind(page.after.unwrap_or_default())
        .bind(page.candidates() as i64)
        .fetch_all(&mut *c)
        .await
        .map_err(unavailable)?;
    let mut rows = Vec::new();
    let mut last = None;
    let mut next_cursor = None;
    for directory in candidates {
        if rows.len() == page.candidates() - 1 {
            next_cursor = last.map(|last| page.next(last));
            break;
        }
        let ordinal = directory.row_sequence;
        let row = project(c, owner, now, directory, cuts).await?;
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
    cuts: &str,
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
            dependencies: Default::default(),
            last_verified_progress: None,
            next_check: Default::default(),
            signals: Default::default(),
        },
        objective: None,
        blockers: BTreeSet::new(),
    };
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
    let goals =
        super::super::goals::list(c, owner, &summary.conversation.id.to_string(), now).await?;
    summary.goals_enabled = goals.goals_enabled;
    summary.goals = goals.goals;
    let work = super::super::work::thread_summary(c, owner, &row.conversation_id, now).await?;
    summary.dependencies = work.dependencies;
    summary.last_verified_progress = work.last_verified_progress;
    summary.next_check = work.next_check;
    if row.enrolled && row.excluded_reason.is_none() {
        summary.signals =
            super::signals::preview(c, owner, now, &row.conversation_id, None, cuts).await?;
    }
    Ok(summary)
}
