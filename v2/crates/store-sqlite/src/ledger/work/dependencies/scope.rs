use super::*;

const GRAPH_LIMIT: usize = 128;

pub(super) struct Scope {
    pub ctes: String,
    pub key: String,
    pub truncated: bool,
    pub cycle: bool,
}

pub(super) fn for_thread(conversation: &str) -> Scope {
    Scope {
        ctes: "mode(detail) AS (VALUES(0)), subjects(kind,id) AS (
           SELECT 'task',id FROM ledger_tasks WHERE owner_id=?1 AND conversation_id=?2
             AND lifecycle IN ('active','planned')
           UNION ALL
           SELECT 'goal',id FROM ledger_goals WHERE owner_id=?1 AND conversation_id=?2
             AND json_extract(state,'$.status') NOT IN ('done','failed')
        )"
        .into(),
        key: conversation.into(),
        truncated: false,
        cycle: false,
    }
}

pub(super) async fn for_subject(c: &mut Conn, owner: &str, subject: WorkSubject) -> Result<Scope> {
    let (seeds, goal) = match subject {
        WorkSubject::Task { .. } => ("SELECT ?2", None),
        WorkSubject::Goal { id } => (GOAL_TASKS, Some(id.to_string())),
    };
    let id = subject.id().to_string();
    let mut tasks: Vec<String> = sqlx::query_scalar(&format!(
        "WITH RECURSIVE seeds(id) AS ({seeds}), reachable(id) AS (
         SELECT id FROM seeds UNION
         SELECT up.id FROM reachable r JOIN ledger_dependencies d ON d.task_id=r.id AND d.owner_id=?1
         JOIN ledger_tasks up ON up.id=d.upstream_task_id AND up.owner_id=d.owner_id
         WHERE d.state='waiting' AND d.kind='task_outcome'
         ORDER BY id LIMIT {}) SELECT id FROM reachable",
        GRAPH_LIMIT + 1,
    ))
    .bind(owner).bind(id).fetch_all(&mut *c).await.map_err(unavailable)?;
    let truncated = tasks.len() > GRAPH_LIMIT;
    tasks.truncate(GRAPH_LIMIT);
    let tasks = serde_json::to_string(&tasks).map_err(unavailable)?;
    let cycle: bool = sqlx::query_scalar(CYCLE)
        .bind(owner)
        .bind(&tasks)
        .fetch_one(c)
        .await
        .map_err(unavailable)?;
    let key = serde_json::json!({"tasks": serde_json::from_str::<serde_json::Value>(&tasks).map_err(unavailable)?, "goal": goal});
    Ok(Scope {
        ctes: "mode(detail) AS (VALUES(1)), subjects(kind,id) AS (
          SELECT 'task',value FROM json_each(?2,'$.tasks') UNION ALL
          SELECT 'goal',json_extract(?2,'$.goal') WHERE json_extract(?2,'$.goal') IS NOT NULL
        )"
        .into(),
        key: key.to_string(),
        truncated,
        cycle,
    })
}

const GOAL_TASKS: &str = "
 SELECT t.id FROM ledger_work_fields f
 JOIN ledger_tasks t ON t.id=f.task_id AND t.owner_id=f.owner_id
 WHERE f.owner_id=?1 AND f.linked_goal_id=?2
 UNION
 SELECT t.id FROM ledger_goals g JOIN json_each(g.state,'$.linked_task_ids') j
 JOIN ledger_tasks t ON t.id=j.value AND t.owner_id=g.owner_id AND t.conversation_id=g.conversation_id
 WHERE g.owner_id=?1 AND g.id=?2 ORDER BY 1";

/// At most GRAPH_LIMIT squared distinct (root, node) pairs. UNION collapses
/// repeated paths and visits through cycles. Only waiting M2 edges recurse.
const CYCLE: &str = "
 WITH RECURSIVE nodes(id) AS (SELECT value FROM json_each(?2)),
 edges(source,target) AS (
  SELECT DISTINCT d.task_id,d.upstream_task_id FROM ledger_dependencies d
   JOIN nodes a ON a.id=d.task_id JOIN nodes b ON b.id=d.upstream_task_id
   WHERE d.owner_id=?1 AND d.kind='task_outcome' AND d.state='waiting'
 ),
 path(root,node) AS (
  SELECT source,target FROM edges UNION
  SELECT p.root,e.target FROM path p JOIN edges e ON e.source=p.node
 )
 SELECT EXISTS(SELECT 1 FROM path WHERE root=node)";
