//! Run observation (ORK-886): correlate open continuations with the runs the
//! existing scheduler started for their inputs. It only reads the inbox and
//! run state the runtime already records and moves the ledger's own
//! correlation record; it never launches, retries, retires or completes
//! anything, and needs no credential. Restart-safe and idempotent: every
//! pass recomputes from durable rows.
//!
//! `queued`/`carried` -> `started` once a run admitted the input (the run is
//! linked to the task); `started` -> `finished` once that run is terminal
//! (`succeeded`, `failed` or `cancelled`; `blocked` still awaits
//! reconciliation); an input retired before any run -> `cancelled`; a started
//! input the runtime re-queued -> back to `queued` (or `carried` for the
//! owner's own message). A ledger input the dispatcher dropped because its
//! source fence failed (every `source-continuation:` intent withdrawn while
//! the input still waits, or its source-superseded retirement) ->
//! `held(source_superseded)`, which an owner resume retries (`rebind.rs`
//! re-queues it once itself when a system Stop cut its source turn). A
//! finished run never completes a task: only `task.complete` does.
//!
//! A ledger input a release cut passed over (retired with `cut-pass:`,
//! ORK-902; the cut pass asks the owner, `cut_pass.rs`): a system
//! continuation (ORK-896) is cancelled like any retired input, and an
//! owner's web answer is held `source_superseded` like a stranded one, so
//! the owner's Resume admits it once more.
//! In an enrolled conversation, a web answer still held after the grace
//! period gets a Needs you notice once per input, after any recent release
//! cut hold (`answer_notice.rs`).
use super::*;

/// One continuation that needs a step, with the facts that decide it. The
/// run that took the input: the one that admitted it, or the running turn
/// it was steered into.
const CANDIDATES: &str = "SELECT x.*,p.state AS run_state FROM (
 SELECT k.id,k.owner_id,k.conversation_id,k.task_id,k.state,k.run_id,k.message_id,k.updated_ms,i.state AS inbox_state,
  coalesce(substr(m.request_key,1,7)='ledger:' OR substr(m.request_key,1,14)='ledger-system:',0) AS ledger_input,
  coalesce(substr(m.request_key,1,7)='ledger:',0) AS answer_input,
  EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.message_id=k.message_id AND substr(q.request_key,1,20)='source-continuation:')
   AND NOT EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.message_id=k.message_id AND substr(q.request_key,1,20)='source-continuation:' AND q.state<>'withdrawn') AS withdrawn,
  EXISTS(SELECT 1 FROM owner_input_retirements r WHERE r.message_id=k.message_id AND substr(r.request_key,1,18)='source-superseded:') AS superseded,
  EXISTS(SELECT 1 FROM owner_input_retirements r WHERE r.message_id=k.message_id AND substr(r.request_key,1,9)='cut-pass:') AS passed_over,
  coalesce(i.admitted_run_id,(SELECT s.run_id FROM production_steering s WHERE s.message_id=k.message_id AND s.owner_id=k.owner_id AND s.state IN ('delivery_unknown','acknowledged'))) AS admitted_run_id
 FROM ledger_continuations k
 LEFT JOIN messages m ON m.id=k.message_id AND m.owner_id=k.owner_id AND m.conversation_id=k.conversation_id
 LEFT JOIN reasoning_inbox i ON i.message_id=m.id AND i.conversation_id=m.conversation_id
 WHERE k.state IN ('queued','carried','started')) x
 LEFT JOIN production_runs p ON p.id=coalesce(x.admitted_run_id,x.run_id) AND p.owner_id=x.owner_id
 WHERE (x.admitted_run_id IS NOT NULL AND (x.state<>'started' OR x.run_id IS NOT x.admitted_run_id))
  OR (x.admitted_run_id IS NULL AND x.inbox_state='retired')
  OR (x.state='started' AND x.message_id IS NOT NULL AND x.admitted_run_id IS NULL AND x.inbox_state='queued')
  OR (x.state='queued' AND x.admitted_run_id IS NULL AND x.inbox_state='queued' AND x.ledger_input AND x.withdrawn)
  OR (x.state='carried' AND x.message_id IS NULL AND x.run_id IS NOT NULL)
  OR (x.state='started' AND p.state IN ('succeeded','failed','cancelled')
      AND (x.message_id IS NULL OR x.admitted_run_id=x.run_id))
 ORDER BY x.updated_ms,x.id LIMIT ?";

#[derive(sqlx::FromRow)]
struct Candidate {
    id: String,
    owner_id: String,
    conversation_id: String,
    task_id: Option<String>,
    state: String,
    run_id: Option<String>,
    message_id: Option<String>,
    inbox_state: Option<String>,
    admitted_run_id: Option<String>,
    run_state: Option<String>,
    ledger_input: bool,
    /// An owner's web answer (M1), not a system continuation.
    answer_input: bool,
    withdrawn: bool,
    superseded: bool,
    passed_over: bool,
}

enum Step {
    Start(String),
    Finish,
    Cancel,
    Requeue,
    Superseded,
}

fn step(k: &Candidate) -> Option<Step> {
    let terminal = matches!(
        k.run_state.as_deref(),
        Some("succeeded" | "failed" | "cancelled")
    );
    let started = k.state == "started";
    if let Some(run) = &k.admitted_run_id {
        return if !started || k.run_id.as_ref() != Some(run) {
            Some(Step::Start(run.clone()))
        } else if terminal {
            Some(Step::Finish)
        } else {
            None
        };
    }
    if k.message_id.is_some() {
        return match k.inbox_state.as_deref() {
            Some("retired") if k.ledger_input && k.superseded => Some(Step::Superseded),
            Some("retired") if k.answer_input && k.passed_over => Some(Step::Superseded),
            Some("retired") => Some(Step::Cancel),
            Some("queued") if started => Some(Step::Requeue),
            Some("queued") if k.state == "queued" && k.ledger_input && k.withdrawn => {
                Some(Step::Superseded)
            }
            _ => None,
        };
    }
    // Carried by a running agent turn (no input of its own).
    match (&k.run_id, started) {
        (Some(run), false) if k.state == "carried" => Some(Step::Start(run.clone())),
        (Some(_), true) if terminal => Some(Step::Finish),
        _ => None,
    }
}

impl Store {
    /// One bounded observation pass over at most `limit` continuations that
    /// need a step; returns how many moved. Takes the write lock only when
    /// a read pass found work.
    pub async fn ledger_observe(&self, limit: u32) -> Result<u32> {
        if self.authority.is_some() {
            return Err(ResourceError::Unauthorized);
        }
        let limit = i64::from(limit.clamp(1, LEDGER_PAGE_MAX));
        let found: Vec<Candidate> = sqlx::query_as(CANDIDATES)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(unavailable)?;
        if found.is_empty() && !super::answer_notice::due(&self.pool, now_ms()).await {
            return Ok(0);
        }
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(unavailable)?;
        let found: Vec<Candidate> = sqlx::query_as(CANDIDATES)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let now = now_ms();
        let mut moved = 0;
        for k in &found {
            if let Some(step) = step(k) {
                moved += u32::from(apply(&mut tx, k, step, now).await?);
            }
        }
        let opened = super::answer_notice::notice_held(&mut tx, now, limit).await;
        tx.commit().await.map_err(unavailable)?;
        for notice in opened {
            notice.log_opened();
        }
        Ok(moved)
    }
}

async fn apply(c: &mut Conn, k: &Candidate, step: Step, now: i64) -> Result<bool> {
    let (state, hold, run, event) = match &step {
        Step::Start(run) => ("started", None, Some(run.as_str()), "continuation.started"),
        Step::Finish => (
            "finished",
            None,
            k.run_id.as_deref(),
            "continuation.finished",
        ),
        Step::Cancel => (
            "cancelled",
            None,
            k.run_id.as_deref(),
            "continuation.cancelled",
        ),
        // The owner's own message stays its carrier; a ledger input queues.
        Step::Requeue if k.ledger_input => ("queued", None, None, "continuation.requeued"),
        Step::Requeue => ("carried", None, None, "continuation.requeued"),
        Step::Superseded => (
            "held",
            Some("source_superseded"),
            k.run_id.as_deref(),
            "continuation.held",
        ),
    };
    let changed = sqlx::query("UPDATE ledger_continuations SET state=?,hold=?,run_id=?,updated_ms=? WHERE id=? AND state=? AND run_id IS ?")
        .bind(state).bind(hold).bind(run).bind(now).bind(&k.id).bind(&k.state).bind(&k.run_id)
        .execute(&mut *c).await.map_err(unavailable)?.rows_affected();
    if changed != 1 {
        return Ok(false);
    }
    if let (Step::Start(run), Some(task)) = (&step, &k.task_id) {
        sqlx::query("INSERT OR IGNORE INTO ledger_task_runs(task_id,owner_id,run_id,linked_ms) VALUES(?,?,?,?)")
            .bind(task).bind(&k.owner_id).bind(run).bind(now)
            .execute(&mut *c).await.map_err(unavailable)?;
    }
    sqlx::query("INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,event,actor,channel,command_id,occurred_ms) VALUES(?,?,'continuation',?,0,?,'system','system',NULL,?)")
        .bind(&k.owner_id).bind(&k.conversation_id).bind(&k.id).bind(event).bind(now)
        .execute(&mut *c).await.map_err(unavailable)?;
    Ok(true)
}
