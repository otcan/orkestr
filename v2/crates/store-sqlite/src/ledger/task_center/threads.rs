use super::{page::Page, snapshot, sql, tasks, unavailable, Conn, ResourceError, Result};
use orkestr_v2_contracts::{
    ledger::LedgerTaskId,
    task_center::{
        GoalThreadCounts, GoalThreadFilter, TaskCenterConversation, TaskCenterProgress,
        TaskCenterState, ThreadListPage, ThreadListQuery, ThreadSummary,
    },
    ConversationId,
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
    pilot: Option<&ConversationId>,
) -> Result<ThreadListPage> {
    let search = query.search.as_deref().unwrap_or("").trim();
    if search.len() > 200 || search.contains('\0') {
        return Err(ResourceError::Invalid);
    }
    let grouped = query.goals.is_some() || !search.is_empty();
    let filter = query.goals.unwrap_or_default();
    let scope = if grouped {
        format!("goal-threads:v2:{filter:?}:{search}")
    } else if query.without_goals == Some(true) {
        "threads:without-goals:v1".into()
    } else {
        "threads:directory:v1".into()
    };
    let mut page = Page::<i64>::new(query.limit, query.cursor.as_deref(), owner, &scope)?;
    let (total, goal_counts, candidates) = if grouped {
        let (counts, candidates) = grouped_page(c, owner, now, search, filter, &page).await?;
        let total = match filter {
            GoalThreadFilter::All => counts.all,
            GoalThreadFilter::WithGoals => counts.with_goals,
            GoalThreadFilter::DecisionNeeded => counts.decision_needed,
            GoalThreadFilter::NoGoalYet => counts.no_goal_yet,
        };
        (total, Some(counts), candidates)
    } else {
        if page.after.is_some_and(|after| after <= 0) {
            return Err(super::page::STALE);
        }
        let visible = if query.without_goals == Some(true) {
            sql::goal_less_threads
        } else {
            sql::visible
        };
        let total: i64 = sqlx::query_scalar(&visible("SELECT count(*) FROM visible"))
            .bind(owner)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
        let candidates = sqlx::query_as(&visible(&sql::directory()))
            .bind(owner)
            .bind(page.after.unwrap_or_default())
            .bind(page.candidates() as i64)
            .fetch_all(&mut *c)
            .await
            .map_err(unavailable)?;
        (total as u64, None, candidates)
    };
    let mut previews = super::signals::previews(
        c,
        owner,
        now,
        candidates
            .iter()
            .take(page.candidates() - 1)
            .filter(|row| row.enrolled && row.excluded_reason.is_none())
            .map(|row| row.conversation_id.as_str())
            .collect(),
        None,
        cuts,
    )
    .await?;
    let mut rows = Vec::new();
    let mut last = None;
    let mut next_cursor = None;
    for (index, directory) in candidates.into_iter().enumerate() {
        if index == page.candidates() - 1 {
            next_cursor = last.map(|last| page.next(last));
            break;
        }
        let ordinal = directory.row_sequence;
        let Ok(conversation) = directory.conversation() else {
            last = Some(ordinal);
            continue;
        };
        let mut row = project(c, owner, now, directory, conversation, grouped).await?;
        row.signals = previews.remove(&row.conversation.id.0).unwrap_or_default();
        if pilot == Some(&row.conversation.id) && row.enrolled && row.goals_enabled {
            let here = row.conversation.id.to_string();
            for goal in &mut row.goals {
                super::super::goal_completion::disposition::attach(c, owner, &here, goal).await;
            }
        }
        if row.enrolled && row.excluded_reason.is_none() {
            row.brief = Some(
                super::super::brief::read(
                    c,
                    owner,
                    &row.conversation.id.to_string(),
                    now,
                    &row.goals,
                )
                .await?,
            );
        }
        if !page.fits(rows.len(), &row)? {
            next_cursor = last.map(|last| page.next(last));
            break;
        }
        rows.push(row);
        last = Some(ordinal);
    }
    Ok(ThreadListPage {
        rows,
        total,
        goal_counts,
        truncated: next_cursor.is_some(),
        next_cursor,
    })
}

async fn grouped_page(
    c: &mut Conn,
    owner: &str,
    now: i64,
    search: &str,
    filter: GoalThreadFilter,
    page: &Page<i64>,
) -> Result<(GoalThreadCounts, Vec<snapshot::Directory>)> {
    let (all, with_goals, decision_needed): (i64, i64, i64) = sqlx::query_as(&sql::goal_threads(
        "SELECT count(*), coalesce(sum(has_goal),0), coalesce(sum(needs_decision),0) FROM goal_threads",
    ))
    .bind(owner)
    .bind(search)
    .bind(now)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let counts = GoalThreadCounts {
        all: all as u64,
        with_goals: with_goals as u64,
        decision_needed: decision_needed as u64,
        no_goal_yet: (all - with_goals) as u64,
    };
    let filter = match filter {
        GoalThreadFilter::All => "all",
        GoalThreadFilter::WithGoals => "with_goals",
        GoalThreadFilter::DecisionNeeded => "decision_needed",
        GoalThreadFilter::NoGoalYet => "no_goal_yet",
    };
    let rows = sqlx::query_as(&sql::goal_directory())
        .bind(owner)
        .bind(search)
        .bind(now)
        .bind(filter)
        .bind(page.after)
        .bind(page.candidates() as i64)
        .fetch_all(c)
        .await
        .map_err(unavailable)?;
    Ok((counts, rows))
}

async fn project(
    c: &mut Conn,
    owner: &str,
    now: i64,
    row: snapshot::Directory,
    conversation: TaskCenterConversation,
    goals_only: bool,
) -> Result<ThreadSummary> {
    let mut thread = Thread {
        summary: ThreadSummary {
            brief: None,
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
            dependencies: Default::default(),
            last_verified_progress: None,
            outcome_before_checkpoint: None,
            next_check: Default::default(),
            unassigned_work: row
                .unassigned_work
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(unavailable)?,
            signals: Default::default(),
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
    let latest_chat =
        super::super::needs_you_chat::latest(c, owner, Some(&row.conversation_id)).await?;
    let latest_chat =
        serde_json::to_string(&latest_chat.get(&row.conversation_id)).map_err(unavailable)?;
    let cards: i64 = sqlx::query_scalar(&sql::card_count())
        .bind(owner)
        .bind(now)
        .bind(&row.conversation_id)
        .bind(latest_chat)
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
    summary.latest_progress = latest.and_then(|(task, occurred_ms)| {
        Some(TaskCenterProgress {
            occurred_ms: occurred_ms?,
            task_id: LedgerTaskId(Uuid::parse_str(&task).ok()?),
        })
    });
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
    let conversation_id = summary.conversation.id.to_string();
    let goals = super::super::goals::list(c, owner, &conversation_id, now).await?;
    summary.goals_enabled = goals.goals_enabled;
    summary.goals = goals.goals;
    let work = super::super::work::thread_summary(c, owner, &conversation_id, now).await?;
    summary.dependencies = work.dependencies;
    summary.last_verified_progress = work.last_verified_progress;
    summary.outcome_before_checkpoint = work.outcome_before_checkpoint;
    summary.next_check = work.next_check;
    Ok(summary)
}
