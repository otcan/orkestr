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
    pub unassigned_work: Option<String>,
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
    #[sqlx(flatten)]
    pub facts: state::TaskFacts,
}

#[derive(sqlx::FromRow)]
struct Request {
    number: i64,
    revision: i64,
    state: String,
    expired: bool,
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
        TaskCenterState::Idle => counters.idle += 1,
        TaskCenterState::ReadyForReview => counters.ready_for_review += 1,
        TaskCenterState::Stalled => counters.stalled += 1,
        TaskCenterState::Completed => counters.completed += 1,
        TaskCenterState::Unknown => counters.unknown += 1,
    }
}

/// Live counters include projection changes from runtime and expiry as well as
/// append-only ledger events. List cursors are independent of this revision.
pub(super) async fn scan(c: &mut Conn, owner: &str, now: i64) -> Result<(Counters, Sha256)> {
    let mut hash = Sha256::new();
    hash.update(owner.as_bytes());
    directory(c, owner, &mut hash).await?;
    let mut counters = exact_counters();
    walk_tasks(c, owner, now, None, |row, status| {
        count_task(&mut counters, status.state);
        hash.update(row.id.as_bytes());
        hash.update(row.revision.to_le_bytes());
        hash.update([status.state as u8]);
        if let Some(reason) = status.reason {
            hash.update(reason.as_bytes());
        }
        hash.update([0]);
    })
    .await?;
    requests(c, owner, now, &mut hash, &mut counters).await?;
    let last_event: i64 = sqlx::query_scalar(sql::OWNER_EVENT)
        .bind(owner)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    hash.update(last_event.to_le_bytes());
    let last_goal_event: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(sequence),0) FROM ledger_goal_events WHERE owner_id=?1",
    )
    .bind(owner)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    hash.update(last_goal_event.to_le_bytes());
    let last_turn_event: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(sequence),0) FROM ledger_turn_disposition_events WHERE owner_id=?1",
    )
    .bind(owner)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    hash.update(last_turn_event.to_le_bytes());
    super::super::work::hash_ask_receipts(c, owner, &mut hash).await?;
    Ok((counters, hash))
}

async fn directory(c: &mut Conn, owner: &str, hash: &mut Sha256) -> Result<()> {
    let statement = sql::visible(&sql::directory());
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
                &row.unassigned_work,
            ] {
                let text = value.as_deref().unwrap_or("");
                hash.update((text.len() as u64).to_le_bytes());
                hash.update(text.as_bytes());
            }
            after = row.row_sequence;
        }
        if done {
            return Ok(());
        }
    }
}

pub(super) async fn walk_tasks(
    c: &mut Conn,
    owner: &str,
    now: i64,
    conversation: Option<&str>,
    mut visit: impl FnMut(Task, state::Status),
) -> Result<()> {
    let statement = sql::task_scan(conversation.is_some());
    let mut after = 0;
    loop {
        let query = sqlx::query_as(&statement)
            .bind(owner)
            .bind(now)
            .bind(after)
            .bind(BATCH);
        let query = match conversation {
            Some(conversation) => query.bind(conversation),
            None => query,
        };
        let rows: Vec<Task> = query.fetch_all(&mut *c).await.map_err(unavailable)?;
        let done = rows.len() < BATCH as usize;
        for row in rows {
            let status = state::derive_status(state::Subject::Task(&row.facts));
            after = row.number;
            visit(row, status);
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
) -> Result<()> {
    let statement = sql::request_scan();
    let latest_chat = super::super::needs_you_chat::latest(c, owner, None).await?;
    let latest_chat = serde_json::to_string(&latest_chat).map_err(unavailable)?;
    let mut after = 0;
    loop {
        let rows: Vec<Request> = sqlx::query_as(&statement)
            .bind(owner)
            .bind(now)
            .bind(after)
            .bind(BATCH)
            .bind(&latest_chat)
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
