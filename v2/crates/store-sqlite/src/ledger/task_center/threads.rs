use super::{page::Page, snapshot, sql, tasks, unavailable, Conn, ResourceError, Result};
use orkestr_v2_contracts::{
    ledger::LedgerTaskId,
    task_center::{
        TaskCenterProgress, TaskCenterState, ThreadListPage, ThreadListQuery, ThreadSummary,
    },
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const BLOCKER_LIMIT: usize = 4;

struct Thread {
    ordinal: i64,
    summary: ThreadSummary,
    objective: Option<(tasks::Key, String)>,
    progress: Option<(i64, i64, String)>,
    blockers: BTreeSet<&'static str>,
}

pub(super) async fn list(
    c: &mut Conn,
    owner: &str,
    now: i64,
    query: &ThreadListQuery,
) -> Result<ThreadListPage> {
    let mut page = Page::<i64>::new(query.limit, query.cursor.as_deref(), "threads".into())?;
    if page.after.is_some_and(|after| after <= 0) {
        return Err(ResourceError::Invalid);
    }
    let mut threads: BTreeMap<String, Thread> = BTreeMap::new();
    let mut total = 0;
    let mut invalid_directory = false;
    let (_, revision) = snapshot::scan(c, owner, now, |entry| match entry {
        snapshot::Entry::Conversation(row) => {
            total += 1;
            if threads.len() == page.candidates()
                || page.after.is_some_and(|after| row.row_sequence <= after)
            {
                return;
            }
            match row.conversation() {
                Ok(conversation) => {
                    threads.insert(
                        row.conversation_id.clone(),
                        Thread {
                            ordinal: row.row_sequence,
                            summary: ThreadSummary {
                                conversation,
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
                            progress: None,
                            blockers: BTreeSet::new(),
                        },
                    );
                }
                Err(_) => invalid_directory = true,
            }
        }
        snapshot::Entry::Task(task, status) => {
            if let Some(thread) = threads.get_mut(&task.conversation_id) {
                snapshot::count_task(&mut thread.summary.counters, status.state);
                if matches!(
                    status.state,
                    TaskCenterState::Waiting | TaskCenterState::Stalled
                ) {
                    thread.blockers.extend(status.reason);
                }
                if let Some(ms) = task.last_progress_ms {
                    if thread
                        .progress
                        .as_ref()
                        .is_none_or(|(last, number, _)| (ms, task.number) > (*last, *number))
                    {
                        thread.progress = Some((ms, task.number, task.id.clone()));
                    }
                }
                if matches!(task.facts.lifecycle.as_str(), "active" | "planned") {
                    let key = tasks::Key::from(task);
                    if thread
                        .objective
                        .as_ref()
                        .is_none_or(|(best, _)| key < *best)
                    {
                        thread.objective = Some((key, task.id.clone()));
                    }
                }
            }
        }
        snapshot::Entry::Card(conversation) => {
            if let Some(thread) = threads.get_mut(conversation) {
                thread.summary.counters.needs_you += 1;
            }
        }
    })
    .await?;
    if invalid_directory {
        return Err(ResourceError::Unavailable);
    }
    let marker = page.marker(&revision)?;
    let mut threads: Vec<_> = threads.into_values().collect();
    threads.sort_by_key(|thread| thread.ordinal);
    let mut rows = Vec::new();
    let mut last = None;
    let mut next_cursor = None;
    for thread in threads {
        let ordinal = thread.ordinal;
        let row = project(c, owner, now, thread).await?;
        if !page.fits(rows.len(), &row)? {
            next_cursor = last.map(|last| page.next(&marker, last));
            break;
        }
        rows.push(row);
        last = Some(ordinal);
    }
    Ok(ThreadListPage {
        rows,
        total,
        truncated: next_cursor.is_some(),
        next_cursor,
    })
}

async fn project(c: &mut Conn, owner: &str, now: i64, thread: Thread) -> Result<ThreadSummary> {
    let mut summary = thread.summary;
    if let Some((_, id)) = thread.objective {
        summary.objective =
            sqlx::query_scalar("SELECT outcome FROM ledger_tasks WHERE owner_id=?1 AND id=?2")
                .bind(owner)
                .bind(id)
                .fetch_optional(&mut *c)
                .await
                .map_err(unavailable)?;
    }
    if let Some((occurred_ms, _, task)) = thread.progress {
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
    Ok(summary)
}
