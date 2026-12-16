//! Read models: the owner's overview, task list, task detail and event feed,
//! and the agent's snapshot of its own conversation. Each read is one
//! transaction, so its parts agree with its `snapshot_sequence`.
use super::rows::{
    continuation, display_of, event, load_task, request, requests_with_answers, response,
    system_continuation, task, DISPLAY_SELECT, TASK_SELECT,
};
use super::*;
use crate::sidebar_visibility::UNLISTED_CONVERSATIONS;
use sqlx::{sqlite::SqliteRow, Row};

/// Every Needs You projection counts the same visible requests before paging.
const NEEDS_YOU: &str = "WHERE r.owner_id=?1 AND r.state IN ('open','response_received')
 AND NOT EXISTS(SELECT 1 FROM unlisted WHERE id=r.conversation_id)
 AND NOT (r.blocking=0 AND EXISTS(SELECT 1 FROM ledger_work_attention a
  WHERE a.owner_id=r.owner_id AND a.request_id=r.id AND a.request_revision=r.revision
   AND a.dormant_ms IS NOT NULL))";
const OLDEST_FIRST: &str = "r.created_ms, r.number";
const PRIORITY_FIRST: &str =
    "coalesce(t.priority,1) DESC, t.deadline_ms IS NULL, t.deadline_ms, r.created_ms, r.number";
const GOAL_REVIEW_JOIN: &str = "LEFT JOIN ledger_goal_proposals gplan ON gplan.request_id=r.id
 LEFT JOIN ledger_goals g ON g.id=gplan.goal_id AND g.owner_id=r.owner_id
 AND g.conversation_id=r.conversation_id";
// Leave space for the count summary within the live channel's 4 MiB read budget.
const NEEDS_YOU_CARD_BYTES: usize = 3 * 1024 * 1024;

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

fn fit_card_bytes(items: &mut Vec<NeedsYouRequest>) -> Result<()> {
    let mut remaining = NEEDS_YOU_CARD_BYTES;
    let mut shown = 0;
    for item in items.iter() {
        let length = serde_json::to_vec(item).map_err(unavailable)?.len() + 1;
        if length > remaining {
            break;
        }
        remaining -= length;
        shown += 1;
    }
    items.truncate(shown);
    Ok(())
}

async fn needs_you(
    c: &mut Conn,
    owner: &str,
    order: &str,
    latest_chat: &str,
) -> Result<Vec<NeedsYouRequest>> {
    let reminder =
        super::needs_you_chat::reminder_needed("json_extract(?3,'$.'||r.conversation_id)");
    let rows = sqlx::query(&format!(
        "{UNLISTED_CONVERSATIONS}
         SELECT r.*,t.title AS task_title,t.number AS task_number,d.name AS conversation_title,
                g.id AS review_goal_id,json_extract(g.state,'$.objective') AS current_objective
         FROM ledger_requests r
         LEFT JOIN ledger_tasks t ON t.id=r.task_id AND t.owner_id=r.owner_id
         LEFT JOIN conversation_directory d ON d.conversation_id=r.conversation_id AND d.owner_id=r.owner_id
         {GOAL_REVIEW_JOIN}
         {NEEDS_YOU} AND {reminder} ORDER BY {order} LIMIT ?2"
    ))
        .bind(owner)
        .bind(i64::from(LEDGER_PAGE_MAX))
        .bind(latest_chat)
        .fetch_all(&mut *c)
        .await
        .map_err(unavailable)?;
    let mut items = rows
        .iter()
        .map(|row| {
            let number: Option<i64> = column(row, "task_number")?;
            let goal_id: Option<String> = column(row, "review_goal_id")?;
            let goal_review = goal_id
                .map(|id| -> Result<_> {
                    Ok(GoalReview {
                        goal_id: LedgerGoalId(Uuid::parse_str(&id).map_err(unavailable)?),
                        current_objective: column(row, "current_objective")?,
                    })
                })
                .transpose()?;
            Ok(NeedsYouRequest {
                request: request(row)?,
                task_title: column(row, "task_title")?,
                task_short_ref: number.map(task_ref),
                conversation_title: column(row, "conversation_title")?,
                goal_review,
                source: None,
                question_anchor: None,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    for item in &mut items {
        item.source = super::request_source::source(c, &item.request, owner).await?;
    }
    Ok(items)
}

pub(super) async fn attach_question_anchors(
    c: &mut Conn,
    owner: &str,
    items: &mut [NeedsYouRequest],
) -> Result<()> {
    let can_anchor = |item: &NeedsYouRequest| {
        item.goal_review.is_none()
            && match item.request.delivery {
                RequestDelivery::InReply => true,
                RequestDelivery::WebOnly => item.request.requires_historical_question_anchor(),
                _ => false,
            }
    };
    let opening_runs: Vec<_> = items
        .iter()
        .filter(|item| can_anchor(item))
        .filter_map(|item| item.request.opened_run_id)
        .collect();
    let sources = crate::production_runtime::accepted_question_sources(c, owner, &opening_runs)
        .await
        .map_err(unavailable)?;
    for item in items {
        if let Some(source) = &item.source {
            item.question_anchor = super::request_source::question_anchor(
                c,
                owner,
                item.request.conversation_id,
                source,
            )
            .await?;
            continue;
        }
        let request = &item.request;
        if !can_anchor(item) {
            continue;
        }
        let Some((conversation, anchor, text)) =
            request.opened_run_id.and_then(|run| sources.get(&run))
        else {
            continue;
        };
        if *conversation != request.conversation_id {
            continue;
        }
        if request.delivery == RequestDelivery::WebOnly {
            if anchor.matches_historical_request(request, text) {
                item.question_anchor = Some(anchor.clone());
            }
            continue;
        }
        // A bare reference can be a status report. Only link the question
        // actually asked by this request revision's accepted reply.
        let question = super::whatsapp::question_words(&request.question);
        if question != "  "
            && super::bind::names_request(text, &request.short_ref)
            && super::whatsapp::question_words(text).contains(&question)
        {
            item.question_anchor = Some(anchor.clone());
        }
    }
    Ok(())
}

impl Store {
    /// A bounded card list and exact owner-scoped badge counts from one read.
    pub async fn ledger_needs_you(
        &self,
        credential: &str,
        owner: &OwnerId,
    ) -> Result<NeedsYouSnapshot> {
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        let me = owner.to_string();
        let latest_chat = super::needs_you_chat::latest(&mut tx, &me, None).await?;
        let latest_chat = serde_json::to_string(&latest_chat).map_err(unavailable)?;
        let mut items = needs_you(&mut tx, &me, OLDEST_FIRST, &latest_chat).await?;
        attach_question_anchors(&mut tx, &me, &mut items).await?;
        fit_card_bytes(&mut items)?;
        let reminder =
            super::needs_you_chat::reminder_needed("json_extract(?2,'$.'||r.conversation_id)");
        let counts: Vec<(String, i64, i64)> = sqlx::query_as(&format!(
            "{UNLISTED_CONVERSATIONS}
             SELECT r.conversation_id,count(*),count(g.id) FILTER (WHERE r.blocking=0)
             FROM ledger_requests r {GOAL_REVIEW_JOIN}
             {NEEDS_YOU} AND {reminder} GROUP BY r.conversation_id"
        ))
        .bind(&me)
        .bind(&latest_chat)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut by_conversation = std::collections::BTreeMap::new();
        let mut total = 0;
        let mut optional_goal_reviews = 0;
        for (conversation, count, reviews) in counts {
            let count = u32::try_from(count).map_err(unavailable)?;
            by_conversation.insert(conversation, count);
            total += u64::from(count);
            optional_goal_reviews += u64::try_from(reviews).map_err(unavailable)?;
        }
        let snapshot_sequence = event_sequence(&mut tx, &me).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(NeedsYouSnapshot {
            truncated: total > items.len() as u64,
            items,
            by_conversation,
            total,
            optional_goal_reviews,
            snapshot_sequence,
        })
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
        let latest_chat = super::needs_you_chat::latest(c, &me, None).await?;
        let latest_chat = serde_json::to_string(&latest_chat).map_err(unavailable)?;
        let needs_you = needs_you(c, &me, PRIORITY_FIRST, &latest_chat)
            .await?
            .into_iter()
            .map(|item| NeedsYouItem {
                waiting_ms: (now - item.request.updated_ms).max(0),
                request: item.request,
                task_title: item.task_title,
                task_short_ref: item.task_short_ref,
                conversation_title: item.conversation_title,
            })
            .collect();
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
        let open_requests: i64 = sqlx::query_scalar(&format!(
            "{UNLISTED_CONVERSATIONS} SELECT count(*) FROM ledger_requests r {NEEDS_YOU}"
        ))
        .bind(&me)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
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
        let dependencies = super::rows::task_dependencies(&mut *c, &me, &key).await?;
        let system_continuations = sqlx::query("SELECT * FROM ledger_system_continuations WHERE task_id=? AND owner_id=? ORDER BY created_ms,rowid")
            .bind(&key).bind(&me).fetch_all(&mut *c).await.map_err(unavailable)?
            .iter().map(system_continuation).collect::<Result<Vec<_>>>()?;
        let agent_plan = sqlx::query_as::<_, (String, String, i64)>(
            "SELECT p.provider, p.items, p.updated_ms FROM (
               SELECT run_id, owner_id FROM ledger_task_runs
               WHERE task_id=? AND owner_id=? ORDER BY linked_ms DESC, rowid DESC LIMIT 1
             ) AS l LEFT JOIN ledger_run_plans p
               ON p.run_id=l.run_id AND p.owner_id=l.owner_id AND p.conversation_id=?
             WHERE p.run_id IS NOT NULL",
        )
        .bind(&key)
        .bind(&me)
        .bind(task.conversation_id.to_string())
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?
        .map(|(provider, items, updated_ms)| -> Result<_> {
            let provider = match provider.as_str() {
                "codex" => LedgerAgentPlanProvider::Codex,
                "claude" => LedgerAgentPlanProvider::Claude,
                _ => return Err(unavailable("invalid run plan provider")),
            };
            Ok(LedgerAgentPlan {
                provider,
                items: serde_json::from_str(&items).map_err(unavailable)?,
                updated_ms,
            })
        })
        .transpose()?;
        let turn_dispositions = super::disposition::for_task(c, &me, &key).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(LedgerTaskDetail {
            turn_dispositions,
            task,
            requests,
            responses,
            continuations,
            runs,
            events,
            dependencies,
            system_continuations,
            agent_plan,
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
        let mut snapshot = super::agent_snapshot::read(
            &mut tx,
            &caller.owner().to_string(),
            conversation,
            caller.run(),
            match &caller {
                Caller::Agent { input, .. } => Some(*input),
                _ => None,
            },
            now_ms(),
        )
        .await?;
        if let Caller::Agent { run_id, input, .. } = &caller {
            if snapshot.enrolled {
                let refreshed = async {
                    let source = super::current_work::refresh_scope(
                        &mut tx,
                        &caller.owner().to_string(),
                        &conversation.to_string(),
                        *run_id,
                        *input,
                    )
                    .await?;
                    if source != *input {
                        snapshot.current_work = Some(
                            super::current_work::read(
                                &mut tx,
                                &caller.owner().to_string(),
                                &conversation.to_string(),
                                *run_id,
                                source,
                                now_ms(),
                            )
                            .await?,
                        );
                    }
                    Ok::<_, ResourceError>(())
                }
                .await;
                if refreshed.is_err() {
                    snapshot.current_work = Some(super::current_work::unavailable_state(
                        conversation.0,
                        *run_id,
                        *input,
                    ));
                }
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(snapshot)
    }
}
