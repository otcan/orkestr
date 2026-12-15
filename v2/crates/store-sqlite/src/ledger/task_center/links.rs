//! Task Center conversation groups and per-message task chips.
use super::super::task_links::numbered_goals;
use super::*;
use orkestr_v2_contracts::ledger::{task_ref, LedgerGoalId, LedgerTaskId, LEDGER_PAGE_MAX};
use orkestr_v2_contracts::task_center::{
    ConversationTaskPage, LinkedTaskChip, TaskGoalContext, TaskGoalGroup, TasksForMessage,
    TasksForMessagesPage, TasksForMessagesQuery,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

// Bound page payloads independently of the number of messages ever linked.
const ROW_LINKS: i64 = 128;
const LOOKUP_MESSAGES: usize = 100;
const LOOKUP_TASKS: i64 = 50;

#[derive(Default)]
pub(super) struct RowLinks {
    pub goal_id: Option<LedgerGoalId>,
    pub goal_context: Option<TaskGoalContext>,
    pub message_ids: Vec<Uuid>,
    pub truncated: bool,
}

pub(super) async fn page_links(
    c: &mut Conn,
    owner: &str,
    task_ids: &[&str],
) -> Result<BTreeMap<String, RowLinks>> {
    let mut links = BTreeMap::<String, RowLinks>::new();
    if task_ids.is_empty() {
        return Ok(links);
    }
    let ids = serde_json::to_string(task_ids).map_err(unavailable)?;
    let goals: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT l.task_id,l.goal_id,
                json_extract(g.state,'$.title'),json_extract(g.state,'$.objective')
         FROM json_each(?1) ids
         CROSS JOIN ledger_task_goal_links l ON l.task_id=ids.value AND l.owner_id=?2
         JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=l.owner_id
         JOIN ledger_goals g ON g.id=l.goal_id AND g.owner_id=t.owner_id AND g.conversation_id=t.conversation_id",
    )
    .bind(&ids)
    .bind(owner)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    for (task, goal, title, objective) in goals {
        let row = links.entry(task).or_default();
        row.goal_id = Some(LedgerGoalId(Uuid::parse_str(&goal).map_err(unavailable)?));
        row.goal_context = title.map(|title| TaskGoalContext { title, objective });
    }
    let messages: Vec<(String, String)> = sqlx::query_as(
        "WITH ranked AS (
            SELECT l.task_id,l.message_id,
                row_number() OVER (PARTITION BY l.task_id ORDER BY l.created_ms,l.message_id) AS ordinal
            FROM json_each(?1) ids
            CROSS JOIN ledger_task_message_links l ON l.owner_id=?2 AND l.task_id=ids.value
         )
         SELECT task_id,message_id FROM ranked WHERE ordinal<=?3 ORDER BY task_id,ordinal",
    )
    .bind(ids)
    .bind(owner)
    .bind(ROW_LINKS + 1)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    for (task, message) in messages {
        let row = links.entry(task).or_default();
        if row.message_ids.len() == ROW_LINKS as usize {
            row.truncated = true;
        } else {
            row.message_ids
                .push(Uuid::parse_str(&message).map_err(unavailable)?);
        }
    }
    Ok(links)
}

impl Store {
    pub async fn task_center_conversation_tasks(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        query: &TaskListQuery,
    ) -> Result<ConversationTaskPage> {
        self.task_center_conversation_tasks_with_cuts(credential, owner, conversation, query, &[])
            .await
    }

    pub async fn task_center_conversation_tasks_with_cuts(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        query: &TaskListQuery,
        cuts: &[String],
    ) -> Result<ConversationTaskPage> {
        if query
            .conversation
            .as_ref()
            .is_some_and(|id| id != conversation)
        {
            return Err(ResourceError::Invalid);
        }
        let query = TaskListQuery {
            conversation: Some(conversation.clone()),
            ..query.clone()
        };
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let me = owner.to_string();
        let here = conversation.to_string();
        let page = tasks::list(&mut tx, &me, now_ms(), &query, &signals::cut_json(cuts)?).await?;
        let goals: Vec<(String, i64, String)> = sqlx::query_as(&format!(
            "WITH numbered AS ({})
             SELECT g.id,n.number,json_extract(g.state,'$.title') FROM numbered n
             JOIN ledger_goals g ON g.id=n.id AND g.owner_id=?1 ORDER BY n.number",
            numbered_goals(),
        ))
        .bind(&me)
        .bind(&here)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut groups = Vec::new();
        let mut slots = BTreeMap::new();
        for (id, number, title) in goals {
            let goal_id = LedgerGoalId(Uuid::parse_str(&id).map_err(unavailable)?);
            slots.insert(goal_id, groups.len());
            groups.push(TaskGoalGroup {
                goal_id: Some(goal_id),
                goal_n: Some(number),
                title,
                tasks: Vec::new(),
            });
        }
        let no_goal = groups.len();
        groups.push(TaskGoalGroup {
            goal_id: None,
            goal_n: None,
            title: "No goal".into(),
            tasks: Vec::new(),
        });
        for mut row in page.rows {
            let index = row
                .goal_id
                .and_then(|id| slots.get(&id))
                .copied()
                .unwrap_or(no_goal);
            if index == no_goal {
                row.goal_id = None;
                row.goal_context = None;
            }
            groups[index].tasks.push(row);
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(ConversationTaskPage {
            groups,
            next_cursor: page.next_cursor,
            total: page.total,
            truncated: page.truncated,
        })
    }

    pub async fn task_center_tasks_for_messages(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        query: &TasksForMessagesQuery,
    ) -> Result<TasksForMessagesPage> {
        if query.message_ids.len() > LOOKUP_MESSAGES.min(LEDGER_PAGE_MAX as usize)
            || query.message_ids.iter().any(Uuid::is_nil)
        {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let me = owner.to_string();
        let here = conversation.to_string();
        visible_conversation(&mut tx, &me, conversation).await?;
        let requested = serde_json::to_string(&query.message_ids).map_err(unavailable)?;
        let rows: Vec<(String, String, i64, String)> = sqlx::query_as(MESSAGE_LOOKUP)
            .bind(requested)
            .bind(&me)
            .bind(&here)
            .bind(LOOKUP_TASKS + 1)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let mut hits = BTreeMap::<Uuid, Vec<LinkedTaskChip>>::new();
        for (message, task, number, title) in rows {
            let message = Uuid::parse_str(&message).map_err(unavailable)?;
            let task_id = LedgerTaskId(Uuid::parse_str(&task).map_err(unavailable)?);
            hits.entry(message).or_default().push(LinkedTaskChip {
                task_id,
                t_ref: task_ref(number),
                title,
            });
        }
        let mut seen = BTreeSet::new();
        let messages = query
            .message_ids
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .map(|message_id| {
                let mut tasks = hits.remove(&message_id).unwrap_or_default();
                let truncated = tasks.len() > LOOKUP_TASKS as usize;
                tasks.truncate(LOOKUP_TASKS as usize);
                TasksForMessage {
                    message_id,
                    tasks,
                    truncated,
                }
            })
            .collect();
        tx.commit().await.map_err(unavailable)?;
        Ok(TasksForMessagesPage { messages })
    }
}

// Drive lookups by the requested IDs so SQLite seeks the full owner/message key.
const MESSAGE_LOOKUP: &str = "WITH requested AS (SELECT DISTINCT value AS id FROM json_each(?1)),
     matching AS (
       SELECT l.message_id,t.id,t.number,t.title,
         row_number() OVER (PARTITION BY l.message_id ORDER BY t.number) AS ordinal
       FROM requested CROSS JOIN ledger_task_message_links l ON l.owner_id=?2 AND l.message_id=requested.id
       JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=l.owner_id
       JOIN messages m ON m.id=l.message_id AND m.owner_id=l.owner_id AND m.conversation_id=t.conversation_id
       WHERE t.conversation_id=?3
     )
     SELECT message_id,id,number,title FROM matching WHERE ordinal<=?4 ORDER BY message_id,number";

#[cfg(test)]
#[tokio::test]
async fn task_center_message_lookup_uses_owner_and_message_key() {
    let case = crate::production_runtime::ledger_fixture::LedgerCase::new().await;
    let plan: Vec<(i64, i64, i64, String)> =
        sqlx::query_as(&format!("EXPLAIN QUERY PLAN {MESSAGE_LOOKUP}"))
            .bind("[]")
            .bind(case.owner().to_string())
            .bind(case.home().to_string())
            .bind(LOOKUP_TASKS + 1)
            .fetch_all(&case.store().pool)
            .await
            .unwrap();
    assert!(
        plan.iter().any(|row| row.3.starts_with("SEARCH l USING ")
            && row.3.ends_with("(owner_id=? AND message_id=?)")),
        "{plan:?}"
    );
    case.finish().await;
}
