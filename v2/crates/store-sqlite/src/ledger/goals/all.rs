use super::{
    read::{self, GoalRead, LATEST_PROPOSAL},
    *,
};
use crate::ledger::task_center::{goal_enrollment, visible, Page, STALE};
use orkestr_v2_contracts::task_center::{
    GoalListPage, GoalListQuery, GoalRow, TaskCenterConversation,
};

const VISIBLE_GOALS: &str =
    "FROM ledger_goals g JOIN visible v ON v.conversation_id=g.conversation_id";

#[derive(FromRow)]
struct Candidate {
    #[sqlx(flatten)]
    goal: GoalRead,
    conversation_id: String,
    name: String,
    enrolled: bool,
    sort_key: String,
    priority: u32,
}

fn candidates_sql() -> String {
    let columns = read::columns();
    let pause = read::linked_pause();
    let enrolled = goal_enrollment("g");
    let priority = super::order::read_position();
    visible(&format!(
        ", candidates AS MATERIALIZED (
            SELECT g.id,v.name,printf('%d:%s', CASE
                WHEN r.state='open' AND (r.expires_ms IS NULL OR r.expires_ms>?2) THEN 0
                WHEN {pause} THEN 2
                ELSE CASE json_extract(g.state,'$.status')
                    WHEN 'active' THEN 1 WHEN 'paused' THEN 2 WHEN 'failed' THEN 2
                    WHEN 'done' THEN 3 ELSE 4 END
                END, g.id) AS sort_key
            {VISIBLE_GOALS}
            LEFT JOIN ledger_requests r ON r.id={LATEST_PROPOSAL}
            WHERE g.owner_id=?1 AND (?3 IS NULL OR sort_key>?3)
            ORDER BY sort_key LIMIT ?4
        )
        SELECT {columns},g.conversation_id,k.name,k.sort_key,{enrolled} AS enrolled, {priority} AS priority
        FROM candidates k JOIN ledger_goals g ON g.id=k.id ORDER BY k.sort_key"
    ))
}

impl Store {
    pub async fn task_center_goals_all(
        &self,
        credential: &str,
        owner: &OwnerId,
        query: &GoalListQuery,
    ) -> Result<GoalListPage> {
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let result = list(&mut tx, &owner.to_string(), now_ms(), query).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(result)
    }
}

async fn list(c: &mut Conn, owner: &str, now: i64, query: &GoalListQuery) -> Result<GoalListPage> {
    let mut page = Page::<String>::new(
        query.limit,
        query.cursor.as_deref(),
        owner,
        "goals:priority:v2",
    )?;
    if let Some(key) = &page.after {
        let (rank, id) = key.split_once(':').ok_or(STALE)?;
        if !matches!(rank, "0" | "1" | "2" | "3" | "4") || Uuid::parse_str(id).is_err() {
            return Err(STALE);
        }
    }
    let total: i64 = sqlx::query_scalar(&visible(&format!(
        "SELECT count(*) {VISIBLE_GOALS} WHERE g.owner_id=?1"
    )))
    .bind(owner)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let candidates: Vec<Candidate> = sqlx::query_as(&candidates_sql())
        .bind(owner)
        .bind(now)
        .bind(page.after.as_deref())
        .bind(page.candidates() as i64)
        .fetch_all(&mut *c)
        .await
        .map_err(unavailable)?;

    let mut rows = Vec::new();
    let mut last = None;
    let mut next_cursor = None;
    for candidate in candidates {
        if rows.len() == page.candidates() - 1 {
            next_cursor = last.map(|key| page.next(key));
            break;
        }
        let mut goal = candidate.goal.project(c, owner, now).await?;
        goal.state.priority = Some(candidate.priority);
        let row = GoalRow {
            conversation: TaskCenterConversation {
                id: ConversationId(
                    Uuid::parse_str(&candidate.conversation_id).map_err(unavailable)?,
                ),
                title: Some(candidate.name),
            },
            enrolled: candidate.enrolled,
            goal,
        };
        if !page.fits(rows.len(), &row)? {
            next_cursor = last.map(|key| page.next(key));
            break;
        }
        rows.push(row);
        last = Some(candidate.sort_key);
    }
    Ok(GoalListPage {
        rows,
        total: total as u64,
        truncated: next_cursor.is_some(),
        next_cursor,
    })
}
