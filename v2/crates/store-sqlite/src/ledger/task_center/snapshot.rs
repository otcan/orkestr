use super::{sql, state, Conn, Result};
use crate::conversation_resources::{unavailable, ResourceError};
use orkestr_v2_contracts::ledger::RequestState;
use orkestr_v2_contracts::task_center::{Counters, TaskCenterConversation, TaskCenterState};
use orkestr_v2_contracts::ConversationId;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const BATCH: i64 = 512;

#[derive(sqlx::FromRow)]
pub(super) struct Directory {
    pub conversation_id: String,
    pub name: String,
    pub row_sequence: i64,
    pub enrolled: bool,
    pub enrollment_source: Option<String>,
    pub excluded_reason: Option<String>,
    pub policy_revision: Option<String>,
}

impl Directory {
    pub fn conversation(&self) -> Result<TaskCenterConversation> {
        Ok(TaskCenterConversation {
            id: ConversationId(Uuid::parse_str(&self.conversation_id).map_err(unavailable)?),
            title: Some(self.name.clone()),
        })
    }
}

#[derive(Clone, sqlx::FromRow)]
pub(super) struct Task {
    pub id: String,
    pub number: i64,
    pub conversation_id: String,
    pub revision: i64,
    pub priority: i64,
    pub deadline_ms: Option<i64>,
    pub updated_ms: i64,
    pub last_progress_ms: Option<i64>,
    #[sqlx(flatten)]
    pub facts: state::TaskFacts,
}

#[derive(sqlx::FromRow)]
struct Request {
    conversation_id: String,
    number: i64,
    revision: i64,
    state: String,
    expired: bool,
}

pub(super) enum Entry<'a> {
    Conversation(&'a Directory),
    Task(&'a Task, state::Status),
    Card(&'a str),
}

pub(super) fn exact_counters() -> Counters {
    Counters {
        exact: true,
        ..Counters::default()
    }
}

pub(super) fn count_task(counters: &mut Counters, state: TaskCenterState) {
    counters.total += 1;
    match state {
        TaskCenterState::NeedsYou => {}
        TaskCenterState::Working => counters.working += 1,
        TaskCenterState::Waiting => counters.waiting += 1,
        TaskCenterState::ReadyForReview => counters.ready_for_review += 1,
        TaskCenterState::Stalled => counters.stalled += 1,
        TaskCenterState::Completed => counters.completed += 1,
        TaskCenterState::Unknown => counters.unknown += 1,
    }
}

/// One snapshot for exact totals, cursor validation and live watch. Walk
/// compact rows through existing owner/number indexes. Full task text and
/// evidence are fetched only for rows that can appear in the response.
pub(super) async fn scan(
    c: &mut Conn,
    owner: &str,
    now: i64,
    mut visit: impl FnMut(Entry<'_>),
) -> Result<(Counters, String)> {
    let mut hash = Sha256::new();
    hash.update(owner.as_bytes());
    directory(c, owner, &mut hash, &mut visit).await?;
    let mut counters = exact_counters();
    tasks(c, owner, now, &mut hash, &mut counters, &mut visit).await?;
    requests(c, owner, now, &mut hash, &mut counters, &mut visit).await?;
    // Revisions of supporting records (answers, dependencies, continuations)
    // can change the view while the task state and visible card totals agree.
    let last_event: i64 = sqlx::query_scalar(&sql::visible(
        "SELECT coalesce(max(sequence),0) FROM ledger_events
         WHERE owner_id=?1 AND conversation_id IN (SELECT conversation_id FROM visible)",
    ))
    .bind(owner)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    hash.update(last_event.to_le_bytes());
    let last_goal_event: i64 = sqlx::query_scalar(&sql::visible(
        "SELECT coalesce(max(sequence),0) FROM ledger_goal_events
         WHERE owner_id=?1 AND conversation_id IN (SELECT conversation_id FROM visible)",
    ))
    .bind(owner)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    hash.update(last_goal_event.to_le_bytes());
    Ok((counters, format!("{:x}", hash.finalize())))
}

async fn directory(
    c: &mut Conn,
    owner: &str,
    hash: &mut Sha256,
    visit: &mut impl FnMut(Entry<'_>),
) -> Result<()> {
    let statement = sql::visible(sql::DIRECTORY);
    let mut after = 0;
    loop {
        let rows: Vec<Directory> = sqlx::query_as(&statement)
            .bind(owner)
            .bind(after)
            .bind(BATCH)
            .fetch_all(&mut *c)
            .await
            .map_err(unavailable)?;
        let done = rows.len() < BATCH as usize;
        for row in rows {
            hash.update(row.conversation_id.as_bytes());
            hash.update((row.name.len() as u64).to_le_bytes());
            hash.update(row.name.as_bytes());
            hash.update([u8::from(row.enrolled)]);
            for value in [
                &row.enrollment_source,
                &row.excluded_reason,
                &row.policy_revision,
            ] {
                let text = value.as_deref().unwrap_or("");
                hash.update((text.len() as u64).to_le_bytes());
                hash.update(text.as_bytes());
            }
            visit(Entry::Conversation(&row));
            after = row.row_sequence;
        }
        if done {
            return Ok(());
        }
    }
}

async fn tasks(
    c: &mut Conn,
    owner: &str,
    now: i64,
    hash: &mut Sha256,
    counters: &mut Counters,
    visit: &mut impl FnMut(Entry<'_>),
) -> Result<()> {
    let statement = sql::task_scan();
    let mut after = 0;
    loop {
        let rows: Vec<Task> = sqlx::query_as(&statement)
            .bind(owner)
            .bind(now)
            .bind(after)
            .bind(BATCH)
            .fetch_all(&mut *c)
            .await
            .map_err(unavailable)?;
        let done = rows.len() < BATCH as usize;
        for row in rows {
            let status = state::derive_status(state::Subject::Task(&row.facts));
            count_task(counters, status.state);
            hash.update(row.id.as_bytes());
            hash.update(row.revision.to_le_bytes());
            hash.update([status.state as u8]);
            if let Some(reason) = status.reason {
                hash.update(reason.as_bytes());
            }
            hash.update([0]);
            after = row.number;
            visit(Entry::Task(&row, status));
        }
        if done {
            return Ok(());
        }
    }
}

async fn requests(
    c: &mut Conn,
    owner: &str,
    now: i64,
    hash: &mut Sha256,
    counters: &mut Counters,
    visit: &mut impl FnMut(Entry<'_>),
) -> Result<()> {
    let statement = sql::request_scan();
    let mut after = 0;
    loop {
        let rows: Vec<Request> = sqlx::query_as(&statement)
            .bind(owner)
            .bind(now)
            .bind(after)
            .bind(BATCH)
            .fetch_all(&mut *c)
            .await
            .map_err(unavailable)?;
        let done = rows.len() < BATCH as usize;
        for row in rows {
            let status = state::derive_status(state::Subject::Request {
                state: RequestState::parse(&row.state).ok_or(ResourceError::Unavailable)?,
                expired: row.expired,
            });
            if status.state == TaskCenterState::NeedsYou {
                counters.needs_you += 1;
                visit(Entry::Card(&row.conversation_id));
            }
            hash.update(row.number.to_le_bytes());
            hash.update(row.revision.to_le_bytes());
            hash.update([status.state as u8]);
            after = row.number;
        }
        if done {
            return Ok(());
        }
    }
}
