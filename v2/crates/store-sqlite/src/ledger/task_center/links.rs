//! Task Center conversation groups and per-message task chips.
use super::super::task_links::{goal_for_task, NUMBERED_GOALS};
use super::*;
use orkestr_v2_contracts::ledger::{task_ref, LedgerGoalId, LedgerTaskId, LEDGER_PAGE_MAX};
use orkestr_v2_contracts::task_center::{
    ConversationTaskPage, LinkedTaskChip, TaskGoalGroup, TasksForMessage, TasksForMessagesPage,
    TasksForMessagesQuery,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

// Bound page payloads independently of the number of messages ever linked.
const ROW_LINKS: i64 = 128;
const LOOKUP_MESSAGES: usize = 100;
const LOOKUP_TASKS: i64 = 50;

pub(super) async fn row_links(
    c: &mut Conn,
    owner: &str,
    task: &str,
) -> Result<(Option<LedgerGoalId>, Vec<Uuid>, bool)> {
    let goal = goal_for_task(c, owner, task).await?;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT message_id FROM ledger_task_message_links WHERE owner_id=? AND task_id=?
         ORDER BY created_ms,message_id LIMIT ?",
    )
    .bind(owner)
    .bind(task)
    .bind(ROW_LINKS + 1)
    .fetch_all(c)
    .await
    .map_err(unavailable)?;
    let truncated = ids.len() > ROW_LINKS as usize;
    let messages = ids
        .iter()
        .take(ROW_LINKS as usize)
        .map(|id| Uuid::parse_str(id).map_err(unavailable))
        .collect::<Result<Vec<_>>>()?;
    Ok((goal, messages, truncated))
}

impl Store {
    pub async fn task_center_conversation_tasks(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        query: &TaskListQuery,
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
        let page = tasks::list(&mut tx, &me, now_ms(), &query).await?;
        let goals: Vec<(String, i64, String)> = sqlx::query_as(&format!(
            "WITH numbered AS ({NUMBERED_GOALS})
             SELECT g.id,n.number,json_extract(g.state,'$.title') FROM numbered n
             JOIN ledger_goals g ON g.id=n.id ORDER BY n.number"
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
            slots.insert(Some(goal_id), groups.len());
            groups.push(TaskGoalGroup {
                goal_id: Some(goal_id),
                goal_n: Some(number),
                title,
                tasks: Vec::new(),
            });
        }
        slots.insert(None, groups.len());
        groups.push(TaskGoalGroup {
            goal_id: None,
            goal_n: None,
            title: "No goal".into(),
            tasks: Vec::new(),
        });
        for row in page.rows {
            let index = slots.get(&row.goal_id).ok_or(ResourceError::Unavailable)?;
            groups[*index].tasks.push(row);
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
        let rows: Vec<(String, String, i64, String)> = sqlx::query_as(
            "WITH requested AS (SELECT DISTINCT value AS id FROM json_each(?1)),
             matching AS (
               SELECT l.message_id,t.id,t.number,t.title,
                 row_number() OVER (PARTITION BY l.message_id ORDER BY t.number) AS ordinal
               FROM requested JOIN ledger_task_message_links l ON l.message_id=requested.id
               JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=l.owner_id
               JOIN messages m ON m.id=l.message_id AND m.owner_id=l.owner_id AND m.conversation_id=t.conversation_id
               WHERE l.owner_id=?2 AND t.conversation_id=?3
             )
             SELECT message_id,id,number,title FROM matching WHERE ordinal<=?4 ORDER BY message_id,number",
        )
        .bind(requested).bind(&me).bind(&here).bind(LOOKUP_TASKS + 1)
        .fetch_all(&mut *tx).await.map_err(unavailable)?;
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
