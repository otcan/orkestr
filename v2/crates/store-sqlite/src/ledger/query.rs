//! Read models: the owner's overview, task list, task detail and event feed,
//! and the agent's snapshot of its own conversation. Each read is one
//! transaction, so its parts agree with its `snapshot_sequence`.
use super::rows::{
    continuation, dependency, display_of, event, load_task, request, requests_with_answers,
    response, system_continuation, task, DISPLAY_SELECT, TASK_SELECT,
};
use super::*;
use sqlx::{sqlite::SqliteRow, Row};

/// Unresolved requests of the owner, most important task first.
const NEEDS_YOU: &str = "SELECT r.*,t.title AS task_title,t.number AS task_number,d.name AS conversation_title
 FROM ledger_requests r
 LEFT JOIN ledger_tasks t ON t.id=r.task_id AND t.owner_id=r.owner_id
 LEFT JOIN conversation_directory d ON d.conversation_id=r.conversation_id AND d.owner_id=r.owner_id
 WHERE r.owner_id=? AND r.state IN ('open','response_received')
 ORDER BY coalesce(t.priority,1) DESC, t.deadline_ms IS NULL, t.deadline_ms, r.created_ms, r.number LIMIT ?";

const AGENT_REQUEST_WINDOW_MS: i64 = 86_400_000;
/// Active tasks the overview derives display counts for (most recently
/// updated first); counts beyond it are left out, never guessed.
const OVERVIEW_ACTIVE_MAX: i64 = 5_000;

fn column<'r, T>(row: &'r SqliteRow, name: &str) -> Result<T>
where
    T: sqlx::Decode<'r, Sqlite> + sqlx::Type<Sqlite>,
{
    row.try_get(name).map_err(unavailable)
}

fn page(limit: u32) -> Result<i64> {
    if (1..=LEDGER_PAGE_MAX).contains(&limit) {
        Ok(i64::from(limit))
    } else {
        Err(ResourceError::Invalid)
    }
}

fn tasks_of(rows: &[SqliteRow]) -> Result<Vec<LedgerTask>> {
    rows.iter().map(task).collect()
}

async fn needs_you(c: &mut Conn, owner: &str, now: i64, limit: i64) -> Result<Vec<NeedsYouItem>> {
    let rows = sqlx::query(NEEDS_YOU)
        .bind(owner)
        .bind(limit)
        .fetch_all(c)
        .await
        .map_err(unavailable)?;
    rows.iter()
        .map(|row| {
            let request = request(row)?;
            let number: Option<i64> = column(row, "task_number")?;
            Ok(NeedsYouItem {
                waiting_ms: (now - request.updated_ms).max(0),
                request,
                task_title: column(row, "task_title")?,
                task_short_ref: number.map(task_ref),
                conversation_title: column(row, "conversation_title")?,
            })
        })
        .collect()
}

impl Store {
    /// A complete owner-scoped snapshot for the web request list and badges.
    pub async fn ledger_needs_you(
        &self,
        credential: &str,
        owner: &OwnerId,
    ) -> Result<Vec<NeedsYouItem>> {
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        // SQLite's negative LIMIT returns all matching rows.
        let items = needs_you(&mut tx, &owner.to_string(), now_ms(), -1).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(items)
    }

    /// `GET /api/v2/ledger`: what needs the owner, and task counts by state.
    pub async fn ledger_overview(
        &self,
        credential: &str,
        owner: &OwnerId,
    ) -> Result<LedgerOverview> {
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        let c: &mut Conn = &mut tx;
        let me = owner.to_string();
        let now = now_ms();
        let needs_you = needs_you(c, &me, now, i64::from(LEDGER_PAGE_MAX)).await?;
        let active = sqlx::query(&format!("{DISPLAY_SELECT} WHERE t.owner_id=? AND t.lifecycle NOT IN ('completed','cancelled') ORDER BY t.updated_ms DESC LIMIT ?"))
            .bind(&me).bind(OVERVIEW_ACTIVE_MAX)
            .fetch_all(&mut *c).await.map_err(unavailable)?;
        let closed: Vec<(String, i64)> = sqlx::query_as("SELECT lifecycle,count(*) FROM ledger_tasks WHERE owner_id=? AND lifecycle IN ('completed','cancelled') GROUP BY lifecycle")
            .bind(&me).fetch_all(&mut *c).await.map_err(unavailable)?;
        let mut counts: Vec<(DisplayState, u32)> =
            DisplayState::ALL.iter().map(|s| (*s, 0)).collect();
        let mut add = |state: DisplayState, n: u32| {
            if let Some(entry) = counts.iter_mut().find(|(s, _)| *s == state) {
                entry.1 += n;
            }
        };
        for row in &active {
            add(display_of(row)?, 1);
        }
        for (lifecycle, n) in closed {
            let state = DisplayState::parse(&lifecycle).ok_or(ResourceError::Unavailable)?;
            add(state, u32::try_from(n).map_err(unavailable)?);
        }
        let open_requests: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_requests WHERE owner_id=? AND state IN ('open','response_received')")
            .bind(&me).fetch_one(&mut *c).await.map_err(unavailable)?;
        let enrolled: i64 =
            sqlx::query_scalar("SELECT count(*) FROM ledger_enrollments WHERE owner_id=?")
                .bind(&me)
                .fetch_one(&mut *c)
                .await
                .map_err(unavailable)?;
        let snapshot_sequence = event_sequence(c, &me).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(LedgerOverview {
            needs_you,
            tasks_by_state: counts,
            open_requests: u32::try_from(open_requests).map_err(unavailable)?,
            enrolled_conversations: u32::try_from(enrolled).map_err(unavailable)?,
            snapshot_sequence,
            generated_ms: now,
        })
    }

    /// `GET /api/v2/ledger/tasks`: newest change first.
    pub async fn ledger_tasks(
        &self,
        credential: &str,
        owner: &OwnerId,
        filter: &LedgerTaskFilter,
    ) -> Result<Vec<LedgerTask>> {
        let limit = page(filter.limit)?;
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        let me = owner.to_string();
        let conversation = filter.conversation.as_ref().map(|c| c.to_string());
        if let Some(conversation) = &conversation {
            let owned: i64 =
                sqlx::query_scalar("SELECT count(*) FROM conversations WHERE id=? AND owner_id=?")
                    .bind(conversation)
                    .bind(&me)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            if owned != 1 {
                return Err(ResourceError::NotFound);
            }
        }
        let rows = sqlx::query(&format!("{TASK_SELECT} WHERE t.owner_id=?1 AND (?2 IS NULL OR t.conversation_id=?2) AND (?3 OR t.lifecycle NOT IN ('completed','cancelled')) ORDER BY t.updated_ms DESC, t.number DESC LIMIT ?4"))
            .bind(&me).bind(&conversation).bind(filter.include_closed).bind(limit)
            .fetch_all(&mut *tx).await.map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        tasks_of(&rows)
    }

    /// `GET /api/v2/ledger/tasks/{id}`: the task with its requests (and
    /// answers), every response, continuations, linked runs with their
    /// observed state, and the latest 50 events of all of them.
    pub async fn ledger_task_detail(
        &self,
        credential: &str,
        owner: &OwnerId,
        id: &LedgerTaskId,
    ) -> Result<LedgerTaskDetail> {
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        let c: &mut Conn = &mut tx;
        let me = owner.to_string();
        let task = load_task(c, &me, id.0).await?;
        let key = id.to_string();
        let rows = sqlx::query(
            "SELECT * FROM ledger_requests WHERE task_id=? AND owner_id=? ORDER BY number",
        )
        .bind(&key)
        .bind(&me)
        .fetch_all(&mut *c)
        .await
        .map_err(unavailable)?;
        let requests = requests_with_answers(c, &me, &rows).await?;
        let responses = sqlx::query("SELECT r.* FROM ledger_responses r JOIN ledger_requests q ON q.id=r.request_id AND q.owner_id=r.owner_id WHERE q.task_id=? AND r.owner_id=? ORDER BY r.created_ms,r.rowid")
            .bind(&key).bind(&me).fetch_all(&mut *c).await.map_err(unavailable)?
            .iter().map(response).collect::<Result<Vec<_>>>()?;
        let continuations = sqlx::query("SELECT * FROM ledger_continuations WHERE task_id=? AND owner_id=? ORDER BY created_ms,rowid")
            .bind(&key).bind(&me).fetch_all(&mut *c).await.map_err(unavailable)?
            .iter().map(continuation).collect::<Result<Vec<_>>>()?;
        let runs = sqlx::query("SELECT l.run_id,l.linked_ms,p.state FROM ledger_task_runs l LEFT JOIN production_runs p ON p.id=l.run_id AND p.owner_id=l.owner_id WHERE l.task_id=? AND l.owner_id=? ORDER BY l.linked_ms,l.rowid")
            .bind(&key).bind(&me).fetch_all(&mut *c).await.map_err(unavailable)?
            .iter()
            .map(|row| {
                Ok(LedgerTaskRun {
                    run_id: Uuid::parse_str(&column::<String>(row, "run_id")?).map_err(unavailable)?,
                    linked_ms: column(row, "linked_ms")?,
                    run_state: column(row, "state")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let events = sqlx::query("SELECT * FROM (SELECT * FROM ledger_events WHERE owner_id=?1 AND (entity_id=?2
              OR entity_id IN (SELECT id FROM ledger_requests WHERE task_id=?2 AND owner_id=?1)
              OR entity_id IN (SELECT r.id FROM ledger_responses r JOIN ledger_requests q ON q.id=r.request_id WHERE q.task_id=?2 AND q.owner_id=?1)
              OR entity_id IN (SELECT id FROM ledger_continuations WHERE task_id=?2 AND owner_id=?1)
              OR entity_id IN (SELECT id FROM ledger_system_continuations WHERE task_id=?2 AND owner_id=?1))
             ORDER BY sequence DESC LIMIT 50) ORDER BY sequence")
            .bind(&me).bind(&key).fetch_all(&mut *c).await.map_err(unavailable)?
            .iter().map(event).collect::<Result<Vec<_>>>()?;
        let dependencies = sqlx::query("SELECT * FROM ledger_dependencies WHERE task_id=? AND owner_id=? ORDER BY created_ms,rowid")
            .bind(&key).bind(&me).fetch_all(&mut *c).await.map_err(unavailable)?
            .iter().map(dependency).collect::<Result<Vec<_>>>()?;
        let system_continuations = sqlx::query("SELECT * FROM ledger_system_continuations WHERE task_id=? AND owner_id=? ORDER BY created_ms,rowid")
            .bind(&key).bind(&me).fetch_all(&mut *c).await.map_err(unavailable)?
            .iter().map(system_continuation).collect::<Result<Vec<_>>>()?;
        tx.commit().await.map_err(unavailable)?;
        Ok(LedgerTaskDetail {
            task,
            requests,
            responses,
            continuations,
            runs,
            events,
            dependencies,
            system_continuations,
        })
    }

    /// `GET /api/v2/ledger/events?after=`: the owner's events in order.
    pub async fn ledger_events_after(
        &self,
        credential: &str,
        owner: &OwnerId,
        after: i64,
        limit: u32,
    ) -> Result<Vec<LedgerEvent>> {
        let limit = page(limit)?;
        if after < 0 {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        let rows = sqlx::query(
            "SELECT * FROM ledger_events WHERE owner_id=? AND sequence>? ORDER BY sequence LIMIT ?",
        )
        .bind(owner.to_string())
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        rows.iter().map(event).collect()
    }

    /// The running agent's view of its own conversation: open tasks,
    /// unresolved requests and requests resolved in the last 24 hours.
    pub async fn ledger_agent_snapshot(
        &self,
        grant: &str,
        conversation: &ConversationId,
    ) -> Result<LedgerAgentSnapshot> {
        let (mut tx, caller) = self.ledger_agent_scope(grant, conversation, false).await?;
        let c: &mut Conn = &mut tx;
        let me = caller.owner().to_string();
        let here = conversation.to_string();
        let enrolled = enrolled(c, &me, &here).await?;
        let rows = sqlx::query(&format!("{TASK_SELECT} WHERE t.owner_id=? AND t.conversation_id=? AND t.lifecycle NOT IN ('completed','cancelled') ORDER BY t.priority DESC, t.number LIMIT ?"))
            .bind(&me).bind(&here).bind(i64::from(LEDGER_PAGE_MAX))
            .fetch_all(&mut *c).await.map_err(unavailable)?;
        let tasks = tasks_of(&rows)?;
        // Unresolved first, newest first, so a page cut drops only the
        // oldest already-resolved ones.
        let rows = sqlx::query("SELECT * FROM ledger_requests WHERE owner_id=? AND conversation_id=? AND (state IN ('open','response_received') OR updated_ms>=?) ORDER BY state IN ('open','response_received') DESC, number DESC LIMIT ?")
            .bind(&me).bind(&here).bind(now_ms() - AGENT_REQUEST_WINDOW_MS).bind(i64::from(LEDGER_PAGE_MAX))
            .fetch_all(&mut *c).await.map_err(unavailable)?;
        let requests = requests_with_answers(c, &me, &rows).await?;
        let snapshot_sequence = event_sequence(c, &me).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(LedgerAgentSnapshot {
            conversation_id: conversation.0,
            enrolled,
            tasks,
            requests,
            snapshot_sequence,
        })
    }
}
