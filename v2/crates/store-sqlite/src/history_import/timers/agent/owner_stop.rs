//! Targeted owner stops for agent timer mutations. Scheduler admission keeps its own cut.
use super::*;
use crate::{
    production_runtime::stop_origin::PLATFORM_CUT_SQL, source_context::NOT_OWNER_STOP_SQL,
};
use unicase::UniCase;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

mod owner_request;
use owner_request::{owner_request, OwnerRequest};

fn fold_text(text: &str) -> String {
    let normalized: String = text.trim().nfkc().collect();
    let folded = UniCase::new(normalized).to_folded_case();
    let unaccented: String = folded.nfkd().filter(|c| !is_combining_mark(*c)).collect();
    unaccented.nfkc().collect()
}

fn label_key(label: &str) -> String {
    let folded = fold_text(label);
    let compact: String = folded.chars().filter(|c| c.is_alphanumeric()).collect();
    if compact.is_empty() {
        folded
    } else {
        compact
    }
}

fn instruction_key(instruction: &str) -> String {
    let body = instruction
        .strip_prefix("[Orkestr timer \"")
        .and_then(|text| text.split_once(INSTRUCTION_SUFFIX))
        .map_or(instruction, |(_, body)| body);
    authority::instruction_digest(&fold_text(body))
}

async fn run_tasks(tx: &mut Transaction<'_, Sqlite>, run: &str) -> Step<Vec<String>> {
    sqlx::query_scalar(include_str!("run_work.sql"))
        .bind(run)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)
}

#[derive(sqlx::FromRow)]
struct Timer {
    namespace: String,
    state: String,
    label: String,
    instruction: Option<String>,
    schedule_json: String,
    created_run: Option<String>,
    stop_cut: Option<i64>,
    terminal_cut: Option<i64>,
    legacy_activity_cut: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Cut {
    sequence: i64,
    run: String,
    namespace: Option<String>,
    #[sqlx(skip)]
    tasks: Vec<String>,
}

async fn owner_cuts(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    after: i64,
) -> Step<Vec<Cut>> {
    let mut cuts: Vec<Cut> = sqlx::query_as(&format!(
        "SELECT e.sequence, r.id AS run, i.namespace
         FROM production_stop_boundaries b
         JOIN events e ON e.id=b.event_id
         JOIN production_cancellations sc ON sc.event_id=b.event_id
         JOIN production_runs r ON r.id=b.run_id
         LEFT JOIN dormant_timer_inputs i ON i.message_id=r.message_id AND i.owner_id=b.owner_id
         WHERE b.owner_id=? AND b.conversation_id=? AND e.sequence>?
           AND NOT ({PLATFORM_CUT_SQL} OR {NOT_OWNER_STOP_SQL})"
    ))
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(after)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    for cut in &mut cuts {
        cut.tasks = run_tasks(tx, &cut.run).await?;
    }
    Ok(cuts)
}

fn same_task(left: &[String], right: &[String]) -> bool {
    left.iter().any(|id| right.contains(id))
}

pub(super) struct Replacement<'a> {
    pub label: &'a str,
    pub instruction: &'a str,
    pub schedule: &'a TimerSchedule,
    pub run: &'a str,
}

struct Incoming<'a> {
    run: &'a str,
    label: String,
    instruction: String,
    schedule: String,
    tasks: Vec<String>,
    firing: Option<String>,
    request: Option<OwnerRequest>,
}

impl Incoming<'_> {
    fn equivalent(&self, timer: &Timer, tasks: &[String]) -> bool {
        self.label == label_key(&timer.label)
            || timer
                .instruction
                .as_deref()
                .is_some_and(|text| self.instruction == instruction_key(text))
            || (self.schedule == timer.schedule_json
                && (self.firing.as_deref() == Some(timer.namespace.as_str())
                    || timer.created_run.as_deref() == Some(self.run)))
            || same_task(&self.tasks, tasks)
    }
}

/// Agent edits are scoped to the timer or ledger work the owner stopped.
/// Returns true when the current owner instruction authorizes renewing the
/// edited timer's scheduler grant.
pub(super) async fn check(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    namespace: Option<Uuid>,
    replacement: Option<Replacement<'_>>,
) -> Step<bool> {
    let timers: Vec<Timer> = sqlx::query_as(
        "SELECT t.namespace, t.state, target.label, a.created_run_id AS created_run,
            COALESCE((SELECT u.instruction FROM agent_timer_instruction_updates u
                      WHERE u.owner_id=t.owner_id AND u.namespace=t.namespace AND u.generation=d.generation
                      ORDER BY u.sequence DESC LIMIT 1), d.instruction) AS instruction,
            t.schedule_json, g.stop_sequence AS stop_cut, json_extract(terminal.receipt,'$') AS terminal_cut,
            CASE WHEN t.state='stopped' AND terminal.command_id IS NULL THEN max(
                COALESCE(g.stop_sequence,0),
                COALESCE((SELECT max(i.scope_sequence) FROM dormant_timer_inputs i
                          JOIN dormant_timer_input_guards ig USING(owner_id,namespace,generation)
                          WHERE i.owner_id=t.owner_id AND i.namespace=t.namespace
                            AND ig.conversation_id=target.conversation_id),0),
                COALESCE((SELECT m.sequence FROM production_runs r JOIN messages m ON m.id=r.message_id
                          WHERE r.id=a.created_run_id AND m.conversation_id=target.conversation_id),0)
            ) END AS legacy_activity_cut
         FROM dormant_timer_targets target
         JOIN dormant_timers t ON t.owner_id=target.owner_id AND t.namespace=target.namespace
         LEFT JOIN agent_timers a ON a.owner_id=t.owner_id AND a.namespace=t.namespace
         LEFT JOIN ledger_command_receipts terminal ON terminal.owner_id=t.owner_id
            AND terminal.scope='timer-control:'||t.namespace AND terminal.command_id='stop'
            AND terminal.kind='timer.stop'
         LEFT JOIN dormant_timer_input_guards g ON g.owner_id=t.owner_id AND g.namespace=t.namespace
            AND g.conversation_id=target.conversation_id
            AND g.generation=(SELECT max(x.generation) FROM dormant_timer_input_guards x
                              WHERE x.owner_id=t.owner_id AND x.namespace=t.namespace
                                AND x.conversation_id=target.conversation_id)
         LEFT JOIN durable_timer_authorities d ON d.owner_id=g.owner_id AND d.namespace=g.namespace
            AND d.generation=g.generation
         WHERE target.owner_id=?1 AND target.conversation_id=?2
           AND t.state IN ('enabled','exhausted','disabled','stopped')
           AND (?3 IS NULL OR t.namespace=?3 OR ?4)"
    )
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(namespace.map(|id| id.to_string()))
    .bind(replacement.is_some())
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    if timers.is_empty() {
        return Ok(false);
    }

    let cuts = match timers
        .iter()
        .filter_map(|timer| timer.stop_cut.or(timer.legacy_activity_cut.map(|_| 0)))
        .min()
    {
        Some(after) => owner_cuts(tx, owner, conversation, after).await?,
        None => Vec::new(),
    };
    if cuts.is_empty() && timers.iter().all(|timer| timer.state != "stopped") {
        return Ok(false);
    }
    let incoming = match replacement {
        Some(change) => Some(Incoming {
            run: change.run,
            label: label_key(change.label),
            instruction: instruction_key(change.instruction),
            schedule: schedule::encode(change.schedule)?,
            tasks: run_tasks(tx, change.run).await?,
            firing: sqlx::query_scalar(
                "SELECT i.namespace FROM production_runs r
                 JOIN dormant_timer_inputs i ON i.message_id=r.message_id AND i.owner_id=r.owner_id
                 WHERE r.id=?",
            )
            .bind(change.run)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?,
            request: owner_request(tx, change.run).await?,
        }),
        None => None,
    };
    let namespace = namespace.map(|id| id.to_string());
    let needs_tasks = cuts.iter().any(|cut| !cut.tasks.is_empty())
        || incoming
            .as_ref()
            .is_some_and(|incoming| !incoming.tasks.is_empty());
    // A replacement created on explicit owner instructions can continue to
    // be edited after that turn. A later Stop still fences it.
    let prior_request = match timers
        .iter()
        .find(|timer| Some(&timer.namespace) == namespace.as_ref())
        .and_then(|timer| timer.created_run.as_deref())
        .filter(|_| incoming.is_some())
    {
        Some(run) => owner_request(tx, run).await?,
        None => None,
    };

    let mut renew = false;
    for timer in timers {
        let tasks = match timer.created_run.as_deref() {
            Some(run) if needs_tasks => run_tasks(tx, run).await?,
            _ => Vec::new(),
        };
        let boundary = timer.terminal_cut.or_else(|| {
            let work_cut = timer
                .stop_cut
                .or(timer.legacy_activity_cut)
                .and_then(|enabled| {
                    cuts.iter()
                        .filter(|cut| {
                            cut.sequence > enabled
                                && (cut.namespace.as_deref() == Some(timer.namespace.as_str())
                                    || timer.created_run.as_deref() == Some(cut.run.as_str())
                                    || same_task(&tasks, &cut.tasks))
                        })
                        .map(|cut| cut.sequence)
                        .max()
                });
            // Older terminal controls recorded no sequence. Use the scoped
            // Stop event when present and otherwise the last known timer
            // activity, so a later explicit owner request can still replace it.
            work_cut.max(timer.legacy_activity_cut)
        });
        let Some(boundary) = boundary else {
            continue;
        };
        let direct = namespace.as_ref() == Some(&timer.namespace);
        let applies = direct
            || incoming
                .as_ref()
                .is_some_and(|incoming| incoming.equivalent(&timer, &tasks));
        if !applies {
            continue;
        }
        if incoming
            .as_ref()
            .and_then(|incoming| incoming.request.as_ref())
            .is_some_and(|request| request.authorizes(&timer, boundary))
        {
            renew |= direct;
            continue;
        }
        if !direct
            && prior_request
                .as_ref()
                .is_some_and(|request| request.authorizes(&timer, boundary))
        {
            continue;
        }
        return Err(AgentTimerRefusal::OwnerStopped);
    }
    Ok(renew)
}
