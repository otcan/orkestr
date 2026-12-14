//! Durable work accountability. This module never starts work or completes a task.
use super::*;
use sqlx::Row;

const PROJECTION: &str = "d.*,(SELECT json_group_array(task_id) FROM
    (SELECT task_id FROM ledger_turn_affected_tasks a WHERE a.run_id=d.run_id ORDER BY task_id))
    AS affected_task_ids";

pub(crate) async fn start(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    run: &str,
    input: &str,
    now: i64,
) -> Result<()> {
    sqlx::query("INSERT OR IGNORE INTO ledger_turn_dispositions(owner_id,conversation_id,run_id,input_message_id,status,revision,created_ms,updated_ms) VALUES(?,?,?,?,'pending',1,?,?)")
        .bind(owner).bind(conversation).bind(run).bind(input).bind(now).bind(now)
        .execute(c).await.map_err(unavailable)?;
    Ok(())
}

pub(super) async fn event(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    run: &str,
    revision: i64,
    event: &str,
    now: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO ledger_turn_disposition_events(owner_id,conversation_id,run_id,revision,event,occurred_ms) VALUES(?,?,?,?,?,?)")
        .bind(owner).bind(conversation).bind(run).bind(revision).bind(event).bind(now)
        .execute(c).await.map_err(unavailable)?;
    Ok(())
}

/// Record which tasks this run actually mutated, not every task in its snapshot.
pub(super) async fn touch(
    c: &mut Conn,
    ctx: &command::Ctx<'_>,
    receipt: &LedgerReceipt,
) -> Result<()> {
    let Caller::Agent {
        conversation,
        run_id,
        input,
        ..
    } = ctx.caller
    else {
        return Ok(());
    };
    if !receipt.applied || receipt.kind == "turn.disposition" {
        return Ok(());
    }
    let here = conversation.to_string();
    let run = run_id.to_string();
    start(c, &ctx.owner, &here, &run, &input.to_string(), ctx.now).await?;
    let mut tasks = Vec::new();
    if let Some(task) = &receipt.task {
        tasks.push(task.id);
    }
    if let Some(stage) = &receipt.staged_question {
        if let Some(task) = stage.draft.task_id {
            tasks.push(task);
        }
    }
    if let Some(WorkRevision {
        subject: WorkSubject::Task { id },
        ..
    }) = &receipt.work
    {
        tasks.push(*id);
    }
    if let Some(request) = &receipt.request {
        let task: Option<String> =
            sqlx::query_scalar("SELECT task_id FROM ledger_requests WHERE owner_id=? AND id=?")
                .bind(&ctx.owner)
                .bind(request.id.to_string())
                .fetch_one(&mut *c)
                .await
                .map_err(unavailable)?;
        if let Some(task) = task {
            tasks.push(LedgerTaskId(Uuid::parse_str(&task).map_err(unavailable)?));
        }
    }
    for task in tasks {
        sqlx::query("INSERT OR IGNORE INTO ledger_turn_affected_tasks(run_id,task_id) VALUES(?,?)")
            .bind(&run)
            .bind(task.to_string())
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
    }
    sqlx::query("UPDATE ledger_turn_dispositions SET mutation_count=mutation_count+1,revision=revision+1,updated_ms=? WHERE owner_id=? AND run_id=?")
        .bind(ctx.now).bind(&ctx.owner).bind(&run).execute(c).await.map_err(unavailable)?;
    Ok(())
}

pub(super) async fn load(
    c: &mut Conn,
    owner: &str,
    run: &str,
) -> Result<Option<LedgerTurnDisposition>> {
    sqlx::query(&format!(
        "SELECT {PROJECTION} FROM ledger_turn_dispositions d WHERE d.owner_id=? AND d.run_id=?"
    ))
    .bind(owner)
    .bind(run)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?
    .as_ref()
    .map(map)
    .transpose()
}
fn map(row: &sqlx::sqlite::SqliteRow) -> Result<LedgerTurnDisposition> {
    let parse =
        |name| -> Result<Uuid> { Uuid::parse_str(row.get::<&str, _>(name)).map_err(unavailable) };
    let conversation = parse("conversation_id")?;
    let raw: Option<String> = row.get("record");
    Ok(LedgerTurnDisposition {
        run_id: parse("run_id")?,
        conversation_id: conversation,
        input_message_id: parse("input_message_id")?,
        status: row.get("status"),
        revision: row.get("revision"),
        affected_task_ids: serde_json::from_str(row.get("affected_task_ids"))
            .map_err(unavailable)?,
        record: raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(unavailable)?,
        reason: row.get("reason"),
        repair_owner: ResponsibleParty::Agent {
            conversation_id: ConversationId(conversation),
        },
        observed_run_state: row.get("observed_run_state"),
        reconciled_by_run_id: row
            .get::<Option<String>, _>("reconciled_by_run_id")
            .as_deref()
            .map(Uuid::parse_str)
            .transpose()
            .map_err(unavailable)?,
        created_ms: row.get("created_ms"),
        updated_ms: row.get("updated_ms"),
    })
}

pub(crate) async fn snapshot(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
) -> Result<Vec<LedgerTurnDisposition>> {
    sqlx::query(&format!("SELECT {PROJECTION} FROM ledger_turn_dispositions d JOIN production_runs r ON r.id=d.run_id AND r.owner_id=d.owner_id WHERE d.owner_id=? AND d.conversation_id=? ORDER BY r.state IN ('starting','running') DESC,d.status='unreconciled' DESC,d.updated_ms DESC,d.run_id LIMIT 20"))
        .bind(owner).bind(conversation).fetch_all(c).await.map_err(unavailable)?.iter().map(map).collect()
}
pub(super) async fn for_task(
    c: &mut Conn,
    owner: &str,
    task: &str,
) -> Result<Vec<LedgerTurnDisposition>> {
    sqlx::query(&format!("SELECT {PROJECTION} FROM ledger_turn_dispositions d JOIN ledger_turn_affected_tasks t ON t.run_id=d.run_id WHERE d.owner_id=? AND t.task_id=? ORDER BY d.created_ms DESC,d.rowid DESC LIMIT 20"))
        .bind(owner).bind(task).fetch_all(c).await.map_err(unavailable)?.iter().map(map).collect()
}

pub(super) async fn task_view(
    c: &mut Conn,
    owner: &str,
    task: &str,
    revision: i64,
) -> Result<Option<TaskDispositionView>> {
    let row = sqlx::query("SELECT d.run_id,d.status,d.reason,d.observed_run_state,d.updated_ms,
        CASE WHEN d.mutation_count=d.recorded_mutation_count THEN
          (SELECT j.value FROM json_each(d.record,'$.tasks') j WHERE json_extract(j.value,'$.task_id')=?2
            AND json_extract(j.value,'$.expected_revision')=?3 LIMIT 1) END AS task
        FROM ledger_turn_dispositions d JOIN ledger_turn_affected_tasks t ON t.run_id=d.run_id
        WHERE d.owner_id=?1 AND t.task_id=?2 ORDER BY d.created_ms DESC,d.rowid DESC LIMIT 1")
        .bind(owner).bind(task).bind(revision).fetch_optional(c).await.map_err(unavailable)?;
    row.map(|row| {
        let task: Option<String> = row.get("task");
        Ok(TaskDispositionView {
            run_id: Uuid::parse_str(row.get("run_id")).map_err(unavailable)?,
            status: row.get("status"),
            reason: row.get("reason"),
            task: task
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(unavailable)?,
            observed_run_state: row.get("observed_run_state"),
            updated_ms: row.get("updated_ms"),
        })
    })
    .transpose()
}

/// Accept the reply without pretending the task is done. A bad/missing disposition
/// becomes a durable agent-owned repair record in the SAME acceptance transaction.
pub(crate) async fn finish(
    c: &mut Conn,
    owner: &str,
    run: &str,
    run_state: &str,
    now: i64,
) -> Result<bool> {
    // Historical runtime fixtures predate the optional ledger. Production
    // startup migrates before accepting work; absent legacy schema has no obligation.
    let present: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='ledger_turn_dispositions')")
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if !present {
        return Ok(false);
    }
    let Some(value) = load(c, owner, run).await? else {
        return Ok(false);
    };
    if value.observed_run_state.as_deref() == Some(run_state) {
        return Ok(false);
    }
    if matches!(value.status.as_str(), "unreconciled" | "reconciled") {
        sqlx::query("UPDATE ledger_turn_dispositions SET observed_run_state=?,revision=revision+1,updated_ms=? WHERE owner_id=? AND run_id=?")
            .bind(run_state).bind(now).bind(owner).bind(run).execute(&mut *c).await.map_err(unavailable)?;
        event(
            c,
            owner,
            &value.conversation_id.to_string(),
            run,
            value.revision + 1,
            &value.status,
            now,
        )
        .await?;
        return Ok(true);
    }
    let reason = if run_state != "succeeded" {
        Some("turn_ended_without_verified_disposition")
    } else if let Some(record) = &value.record {
        let (changed, recorded): (i64,i64) = sqlx::query_as("SELECT mutation_count,recorded_mutation_count FROM ledger_turn_dispositions WHERE owner_id=? AND run_id=?")
            .bind(owner).bind(run).fetch_one(&mut *c).await.map_err(unavailable)?;
        if changed != recorded {
            Some("work_changed_after_disposition")
        } else {
            match super::disposition_validate::validate(
                c,
                owner,
                &value.conversation_id.to_string(),
                record,
                now,
            )
            .await
            {
                Ok(()) => None,
                Err(ResourceError::Unavailable) => return Err(ResourceError::Unavailable),
                Err(_) => Some("disposition_no_longer_matches_work"),
            }
        }
    } else {
        Some("turn_disposition_missing")
    };
    let status = if reason.is_some() {
        "unreconciled"
    } else {
        "recorded"
    };
    sqlx::query("UPDATE ledger_turn_dispositions SET status=?,reason=?,observed_run_state=?,revision=revision+1,updated_ms=? WHERE owner_id=? AND run_id=? AND revision=?")
        .bind(status).bind(reason).bind(run_state).bind(now).bind(owner).bind(run).bind(value.revision)
        .execute(&mut *c).await.map_err(unavailable)?;
    event(
        c,
        owner,
        &value.conversation_id.to_string(),
        run,
        value.revision + 1,
        status,
        now,
    )
    .await?;
    Ok(true)
}

impl Store {
    /// Restart-safe bounded recovery for failed/cancelled/blocked runs. No retries,
    /// no owner question, no provider launch and no task lifecycle mutation.
    pub async fn ledger_reconcile_turns(&self, limit: u32) -> Result<u32> {
        if self.authority.is_some() {
            return Err(ResourceError::Unauthorized);
        }
        let limit = i64::from(limit.clamp(1, LEDGER_PAGE_MAX));
        const SQL: &str = "SELECT d.owner_id,d.run_id,r.state FROM ledger_turn_dispositions d JOIN production_runs r ON r.id=d.run_id AND r.owner_id=d.owner_id WHERE d.status IN ('pending','recorded','unreconciled') AND r.state IN ('succeeded','failed','cancelled','blocked') AND d.observed_run_state IS NOT r.state ORDER BY d.updated_ms,d.run_id LIMIT ?";
        let rows: Vec<(String, String, String)> = sqlx::query_as(SQL)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(unavailable)?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(unavailable)?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(SQL)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let mut changed = 0;
        for (owner, run, state) in rows {
            super::work_turn::record(&mut tx, &run, state != "succeeded").await?;
            let observed: bool = sqlx::query_scalar("SELECT observed_run_state IS ? FROM ledger_turn_dispositions WHERE owner_id=? AND run_id=?")
                .bind(&state).bind(&owner).bind(&run).fetch_one(&mut *tx).await.map_err(unavailable)?;
            changed += u32::from(observed);
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(changed)
    }
}
