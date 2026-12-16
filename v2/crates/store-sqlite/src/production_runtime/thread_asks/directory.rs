//! Bounded reads over existing thread-ask grants. Reading never admits work.
use super::*;
use orkestr_v2_contracts::{
    ledger::{LedgerGoalId, LedgerTaskId, TaskControl, TaskLifecycle, WorkBrief},
    ThreadWorkBrief, ThreadWorkDirectory, ThreadWorkGoal, ThreadWorkTask,
};

fn compact(value: &str, max: usize) -> String {
    if value.len() <= max {
        value.to_owned()
    } else {
        format!("{}…", &value[..value.floor_char_boundary(max - 3)])
    }
}

pub(super) async fn available_source(
    tx: &mut SqliteConnection,
    caller: &Caller,
    source: &ConversationId,
) -> R<()> {
    if unavailable_conversation(tx, &caller.owner, &source.to_string()).await? {
        return Err(ResourceError::Conflict(
            "thread_ask_conversation_unavailable",
        ));
    }
    Ok(())
}

pub(super) async fn target_access(
    tx: &mut SqliteConnection,
    caller: &Caller,
    source: &ConversationId,
    target: &ConversationId,
) -> R<()> {
    available_source(tx, caller, source).await?;
    if source == target {
        return Err(ResourceError::Conflict("thread_ask_self"));
    }
    if caller
        .targets
        .as_ref()
        .is_some_and(|ids| !ids.contains(target))
    {
        return Err(ResourceError::Conflict("thread_ask_target_not_allowed"));
    }
    let owned: i64 =
        sqlx::query_scalar("SELECT count(*) FROM conversations WHERE id=? AND owner_id=?")
            .bind(target.to_string())
            .bind(caller.owner.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| ResourceError::NotFound)?;
    if owned != 1 {
        return Err(ResourceError::NotFound);
    }
    if unavailable_conversation(tx, &caller.owner, &target.to_string()).await? {
        return Err(ResourceError::Conflict("thread_ask_target_unavailable"));
    }
    Ok(())
}

pub(super) async fn targets_in(
    tx: &mut SqliteConnection,
    caller: &Caller,
    source: &ConversationId,
    after: Option<&ConversationId>,
    limit: i64,
) -> R<Vec<ThreadAskTarget>> {
    available_source(tx, caller, source).await?;
    let targets = caller
        .targets
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(unavailable)?;
    let rows = sqlx::query(
        "SELECT c.id,coalesce(d.name,'Assistant') AS name,
         (SELECT json_extract(g.state,'$.title') FROM ledger_goals g
          WHERE g.owner_id=c.owner_id AND g.conversation_id=c.id AND json_extract(g.state,'$.status')='active'
          ORDER BY coalesce(json_extract(g.state,'$.priority'),2147483647),g.id LIMIT 1) AS purpose
         FROM conversations c LEFT JOIN conversation_directory d ON d.conversation_id=c.id
         WHERE c.owner_id=?1 AND c.id!=?2 AND c.id>?3
          AND (?4 IS NULL OR c.id IN (SELECT value FROM json_each(?4)))
          AND NOT EXISTS(SELECT 1 FROM restricted_threads r WHERE r.conversation_id=c.id AND r.enabled=1)
          AND NOT EXISTS(SELECT 1 FROM whatsapp_chat_provisions p WHERE p.owner_id=c.owner_id AND p.conversation_id=c.id AND p.archived=1)
         ORDER BY c.id LIMIT ?5",
    )
    .bind(caller.owner.to_string())
    .bind(source.to_string())
    .bind(after.map(ToString::to_string).unwrap_or_default())
    .bind(targets)
    .bind(limit)
    .fetch_all(tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|row| {
            Ok(ThreadAskTarget {
                conversation_id: ConversationId(uuid(row.get("id"))?),
                name: label(row.get("name")),
                purpose: row
                    .get::<Option<String>, _>("purpose")
                    .map(|text| compact(&text, 140)),
            })
        })
        .collect()
}

impl Store {
    /// Small metadata directory. A listing grants no ability to send or write.
    pub async fn thread_work_directory(
        &self,
        grant: &str,
        source: &ConversationId,
        after: Option<&ConversationId>,
        limit: u16,
    ) -> R<ThreadWorkDirectory> {
        if !(1..=50).contains(&limit) || after.is_some_and(|id| id.0.is_nil()) {
            return Err(ResourceError::Invalid);
        }
        let (mut tx, caller) = self.thread_ask_scope(grant, source, false).await?;
        let mut threads = targets_in(&mut tx, &caller, source, after, i64::from(limit) + 1).await?;
        let more = threads.len() > usize::from(limit);
        threads.truncate(usize::from(limit));
        let next_after = if more {
            threads.last().map(|item| item.conversation_id.clone())
        } else {
            None
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(ThreadWorkDirectory {
            threads,
            next_after,
        })
    }

    /// Inspect only this permitted thread's short canonical context on demand.
    pub async fn thread_work_brief(
        &self,
        grant: &str,
        source: &ConversationId,
        target: &ConversationId,
    ) -> R<ThreadWorkBrief> {
        let (mut tx, caller) = self.thread_ask_scope(grant, source, false).await?;
        target_access(&mut tx, &caller, source, target).await?;
        let owner = caller.owner.to_string();
        let target_id = target.to_string();
        let rows = sqlx::query(
            "SELECT id,revision,json_extract(state,'$.title') AS title,json_extract(state,'$.objective') AS objective
             FROM ledger_goals WHERE owner_id=? AND conversation_id=? AND json_extract(state,'$.status')='active'
             ORDER BY coalesce(json_extract(state,'$.priority'),2147483647),id LIMIT 4",
        ).bind(&owner).bind(&target_id).fetch_all(&mut *tx).await.map_err(unavailable)?;
        let more_goals = rows.len() > 3;
        let goals = rows
            .iter()
            .take(3)
            .map(|row| {
                Ok(ThreadWorkGoal {
                    id: LedgerGoalId(uuid(row.get("id"))?),
                    revision: row.get("revision"),
                    title: compact(row.get("title"), 140),
                    objective: row
                        .get::<Option<String>, _>("objective")
                        .map(|text| compact(&text, 240)),
                })
            })
            .collect::<R<Vec<_>>>()?;
        let rows = sqlx::query(
            "SELECT id,revision,title,next_step,lifecycle,control FROM ledger_tasks
             WHERE owner_id=? AND conversation_id=? AND lifecycle IN ('planned','active')
             ORDER BY priority DESC,number LIMIT 4",
        )
        .bind(&owner)
        .bind(&target_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let more_tasks = rows.len() > 3;
        let tasks = rows
            .iter()
            .take(3)
            .map(|row| {
                Ok(ThreadWorkTask {
                    id: LedgerTaskId(uuid(row.get("id"))?),
                    revision: row.get("revision"),
                    title: compact(row.get("title"), 140),
                    next_step: row
                        .get::<Option<String>, _>("next_step")
                        .map(|text| compact(&text, 200)),
                    lifecycle: TaskLifecycle::parse(row.get("lifecycle"))
                        .ok_or(ResourceError::Unavailable)?,
                    control: TaskControl::parse(row.get("control"))
                        .ok_or(ResourceError::Unavailable)?,
                })
            })
            .collect::<R<Vec<_>>>()?;
        let context = sqlx::query("SELECT approach,lesson,constraints FROM ledger_work_briefs WHERE owner_id=? AND conversation_id=?")
            .bind(&owner).bind(&target_id).fetch_optional(&mut *tx).await.map_err(unavailable)?
            .map(|row| WorkBrief {
                approach: row.get::<Option<String>, _>("approach").map(|text| compact(&text, 240)),
                lesson: row.get::<Option<String>, _>("lesson").map(|text| compact(&text, 240)),
                constraints: row.get::<Option<String>, _>("constraints").map(|text| compact(&text, 240)),
            });
        let brief = ThreadWorkBrief {
            conversation_id: target.clone(),
            name: name(&mut tx, &target_id).await?,
            observed_ms: now_ms(),
            context,
            goals,
            tasks,
            more_goals,
            more_tasks,
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(brief)
    }
}
