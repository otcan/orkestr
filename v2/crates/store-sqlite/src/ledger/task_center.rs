//! Read-only Task Center projection over canonical ledger and runtime facts.
use super::{now_ms, unavailable, Conn, ResourceError, Result, Store};
use orkestr_v2_contracts::ledger::{LedgerTaskId, OwnerTaskStatus};
use orkestr_v2_contracts::task_center::{
    TaskCenterSnapshot, TaskListPage, TaskListQuery, ThreadListPage, ThreadListQuery,
};
use orkestr_v2_contracts::{ConversationId, OwnerId};

#[path = "task_center/links.rs"]
mod links;
#[path = "task_center/page.rs"]
mod page;
#[path = "task_center/snapshot.rs"]
mod snapshot;
#[path = "task_center/sql.rs"]
mod sql;
#[path = "task_center/state.rs"]
mod state;
#[path = "task_center/tasks.rs"]
mod tasks;
#[path = "task_center/threads.rs"]
mod threads;

pub(super) use page::{Page, STALE};
pub(super) use sql::{goal_enrollment, visible};

impl Store {
    pub async fn task_center_counters(
        &self,
        credential: &str,
        owner: &OwnerId,
    ) -> Result<TaskCenterSnapshot> {
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let (counters, snapshot_revision) =
            snapshot::scan(&mut tx, &owner.to_string(), now_ms()).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(TaskCenterSnapshot {
            counters,
            snapshot_revision,
        })
    }

    pub async fn task_center_tasks(
        &self,
        credential: &str,
        owner: &OwnerId,
        query: &TaskListQuery,
    ) -> Result<TaskListPage> {
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let value = tasks::list(&mut tx, &owner.to_string(), now_ms(), query).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(value)
    }

    pub async fn task_center_threads(
        &self,
        credential: &str,
        owner: &OwnerId,
        query: &ThreadListQuery,
    ) -> Result<ThreadListPage> {
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let value = threads::list(&mut tx, &owner.to_string(), now_ms(), query).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(value)
    }
}

pub(super) async fn visible_conversation(
    c: &mut Conn,
    owner: &str,
    conversation: &ConversationId,
) -> Result<()> {
    let visible: bool = sqlx::query_scalar(&sql::visible(
        "SELECT EXISTS(SELECT 1 FROM visible WHERE conversation_id=?2)",
    ))
    .bind(owner)
    .bind(conversation.to_string())
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    if !visible {
        return Err(ResourceError::NotFound);
    }
    Ok(())
}

pub(super) async fn owner_status(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    now: i64,
) -> Result<OwnerTaskStatus> {
    let task: snapshot::Task = sqlx::query_as(&sql::task_by_id())
        .bind(owner)
        .bind(now)
        .bind(task.to_string())
        .fetch_one(c)
        .await
        .map_err(unavailable)?;
    let status = state::derive_status(state::Subject::Task(&task.facts));
    Ok(state::owner_status(&task.facts, status))
}

#[cfg(test)]
pub(super) async fn counters_at(
    c: &mut Conn,
    owner: &OwnerId,
    now: i64,
) -> Result<orkestr_v2_contracts::task_center::Counters> {
    snapshot::scan(c, &owner.to_string(), now)
        .await
        .map(|(counters, _)| counters)
}
