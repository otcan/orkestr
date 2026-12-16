//! Agent-facing timers (TASK-52): a running Deep turn lists, creates,
//! cancels, pauses, resumes and skips timers of its OWN conversation.
//!
//! Authority follows the thread-ask grant (#341): the owner issues a
//! per-conversation agent-timer grant (shown once, stored as a hash). The
//! grant is separate from the thread-ask grant, so neither implies the other.
//! It only works while its conversation has a dispatched Deep run, and every
//! step is pinned to that run in the audit. The conversation always comes
//! from the grant: a request names no conversation, a created timer is
//! mapped to the grant's conversation immutably, and a namespace of any other
//! conversation reads as not found. Fast never gets this tool: it runs in the
//! read-only sandbox, it is never given the grant, and a Fast run alone does
//! not satisfy the running-Deep check.
//!
//! Caps: at most `AGENT_TIMER_ACTIVE_MAX` live agent-created timers and
//! `AGENT_TIMER_HOURLY_CREATES_MAX` creates and upserts per hour per
//! conversation, and a rolling 24-hour create cap per conversation that the
//! owner sets (`agent_timer_limits`: the server default, 24, for chats with
//! other people; `owner_only`, 200 by default; a fixed number; or off). An
//! upsert moves the conversation's timer with the same label instead of
//! creating one and never counts against the daily cap; a turn started by
//! a timer may control timers and create one-shot timers, never a recurring
//! one (no self-perpetuating chains); a
//! one-shot run at least 2 minutes ahead; a recurring rule never more often
//! than every 10 minutes; pauses of at most 60 days. Stop and rollback stay
//! owner-only, and an agent cancel is an ordinary disable the owner can undo.
//! Every authenticated attempt is audited (refusals throttled).
use super::thread_asks::{name, running_deep, unavailable_conversation};
use super::*;
use crate::conversation_resources::{now_ms, owned};
use crate::history_import::timers::{
    agent::{
        agent_namespace, agent_schedule, agent_timer_by_label, agent_timer_control,
        agent_timer_create, agent_timer_instruction as instruction, agent_timer_list,
        agent_timer_one, agent_timer_reschedule, agent_timers_created_since, agent_timers_live,
        AgentTimerEdit, AgentTimerFacts, AgentTimerNew,
    },
    authority::store_clock,
    local_time_label,
    policy::FOREVER_MS,
    TimerSchedule, TimerState,
};
use crate::ResourceError;
use orkestr_v2_contracts::{
    AgentTimerControl, AgentTimerCreate, AgentTimerGrant, AgentTimerGrantDirectory,
    AgentTimerGrantEntry, AgentTimerGrantIssued, AgentTimerList, AgentTimerReceipt,
    AgentTimerSchedule, AgentTimerView, ConversationId, AGENT_TIMER_ACTIVE_MAX,
    AGENT_TIMER_HOURLY_CREATES_MAX, AGENT_TIMER_REFUSALS_MAX,
};
use sqlx::{sqlite::SqliteRow, Acquire, Sqlite, Transaction};
mod attachments;
pub(crate) use attachments::{agent_grant_turn, agent_has_ledger_read};
#[cfg(test)]
mod attachments_tests;
mod grant;
mod limits;
pub(crate) use limits::daily_cap;
mod receipt;
use receipt::{Mutation, MutationKey};

/// Audit outcome of an upsert that moved an existing timer (operation
/// `create`, so the audit schema is unchanged). Counts toward the hourly cap,
/// never toward the daily one, and is not a refusal.
const UPSERTED: &str = "upserted";

type R<T> = std::result::Result<T, ResourceError>;
fn unavailable(error: impl std::any::Any) -> ResourceError {
    crate::store_diagnostics::unavailable(&error, concat!(module_path!(), "::unavailable"));
    ResourceError::Unavailable
}
fn grant_hash(grant: &str) -> String {
    crate::digest(&format!("orkestr-v2-agent-timer-grant:{grant}"))
}
fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn uuid(value: &str) -> R<Uuid> {
    Uuid::parse_str(value).map_err(unavailable)
}

/// Grant holder's derived scope; never constructed from request fields.
struct Caller {
    owner: OwnerId,
    generation: i64,
}
async fn caller_in(
    tx: &mut Transaction<'_, Sqlite>,
    grant: &str,
    conversation: &ConversationId,
) -> R<Caller> {
    let row = sqlx::query(
        "SELECT owner_id,generation FROM agent_timer_grants WHERE conversation_id=? AND grant_hash=?",
    )
    .bind(conversation.to_string())
    .bind(grant_hash(grant))
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::Unauthorized)?;
    let owner = OwnerId(uuid(row.get("owner_id")).map_err(|_| ResourceError::Unauthorized)?);
    owned(tx, &owner, conversation).await?;
    Ok(Caller {
        owner,
        generation: row.get("generation"),
    })
}

fn request_digest(request: &AgentTimerCreate) -> R<String> {
    let body = serde_json::to_string(&serde_json::json!([
        "orkestr.agent-timer.create.v1",
        request.label,
        request.schedule,
        request.text
    ]))
    .map_err(unavailable)?;
    Ok(crate::digest(&body))
}

fn state_text(state: TimerState) -> &'static str {
    match state {
        TimerState::Paused => "paused",
        TimerState::Enabled => "enabled",
        TimerState::Disabled => "disabled",
        TimerState::Stopped => "stopped",
        TimerState::RolledBack => "rolled_back",
        TimerState::Exhausted => "exhausted",
    }
}
fn describe(schedule: &TimerSchedule) -> String {
    let clock = |m: u16| format!("{:02}:{:02}", m / 60, m % 60);
    match schedule {
        TimerSchedule::Once { due_ms } => format!(
            "once at {}",
            local_time_label("UTC", *due_ms).unwrap_or_else(|| due_ms.to_string())
        ),
        TimerSchedule::Interval { every_ms } => format!("every {} minutes", every_ms / 60_000),
        TimerSchedule::UtcClock {
            weekly,
            minute_of_day,
        } => format!(
            "{} at {} UTC",
            if *weekly { "weekly" } else { "daily" },
            clock(*minute_of_day)
        ),
        TimerSchedule::ZonedClock {
            timezone,
            weekday,
            minute_of_day,
        } => match weekday {
            Some(day) => format!("weekly (day {day}) at {} {timezone}", clock(*minute_of_day)),
            None => format!("daily at {} {timezone}", clock(*minute_of_day)),
        },
        TimerSchedule::Calendar(rule) => rule.describe(),
        TimerSchedule::Event => "on trigger events".into(),
        TimerSchedule::Dormant { .. } => "dormant legacy cadence".into(),
    }
}
fn view(facts: &AgentTimerFacts, now: i64) -> AgentTimerView {
    let listing = &facts.listing;
    let receipt = &listing.detail.receipt;
    AgentTimerView {
        namespace: receipt.namespace,
        label: listing.label.clone(),
        state: state_text(receipt.state).into(),
        schedule: describe(&listing.detail.schedule),
        next_due_ms: receipt.next_due_ms.filter(|due| *due < FOREVER_MS),
        pause_until_ms: listing.policy.pause_until_ms.filter(|until| *until > now),
        created_by_agent: facts.created_by_agent,
    }
}

#[allow(clippy::too_many_arguments)]
async fn audit(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: Option<&str>,
    generation: i64,
    operation: &str,
    namespace: Option<Uuid>,
    request_key: &str,
    outcome: &str,
) -> R<()> {
    sqlx::query("INSERT INTO agent_timer_audit(owner_id,conversation_id,run_id,grant_generation,operation,namespace,request_key,outcome,at_ms) VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(owner.to_string()).bind(conversation.to_string()).bind(run).bind(generation)
        .bind(operation).bind(namespace.map(|n| n.to_string())).bind(request_key).bind(outcome).bind(now_ms())
        .execute(tx).await.map_err(unavailable)?;
    Ok(())
}

/// Whether the running turn serves a timer occurrence's input, or a task
/// ledger system continuation's (ORK-896): both run without the owner, so
/// neither may set a recurring timer that would bypass every cap.
async fn timer_started(tx: &mut SqliteConnection, input: &str) -> Step<bool> {
    let n: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM dormant_timer_inputs WHERE message_id=?1)+(SELECT count(*) FROM ledger_system_continuations WHERE message_id=?1)")
        .bind(input)
        .fetch_one(tx)
        .await
        .map_err(|_| "agent_timer_unavailable")?;
    Ok(n != 0)
}

/// Refusal codes of one step; mapped to HTTP statuses by the server.
type Step<T> = std::result::Result<T, &'static str>;

/// Settle one step inside its savepoint: an accepted step commits with its
/// audit row and receipt; a refused one is rolled back entirely.
async fn settle(
    mut savepoint: Transaction<'_, Sqlite>,
    step: Step<Mutation>,
    caller: &Caller,
    conversation: &ConversationId,
    run: Option<&str>,
    key: &MutationKey<'_>,
) -> R<Step<AgentTimerReceipt>> {
    let owner = &caller.owner;
    let fresh = matches!(&step, Ok(Mutation::Fresh { .. }));
    let (namespace, changed, outcome, snapshot) = match step {
        Ok(Mutation::Fresh {
            namespace,
            changed,
            outcome,
        }) => (namespace, changed, outcome, None),
        Ok(Mutation::Replay(timer)) => (timer.namespace, false, "replayed", Some(timer)),
        Ok(Mutation::LegacyReplay(namespace)) => (namespace, false, "replayed", None),
        Err(code) => {
            savepoint.rollback().await.map_err(unavailable)?;
            return Ok(Err(code));
        }
    };
    let timer = match snapshot {
        Some(timer) => timer,
        None => {
            let now = store_clock(&mut savepoint)
                .await
                .map_err(|_| ResourceError::Unavailable)?;
            match agent_timer_one(&mut savepoint, owner, conversation, namespace).await {
                Ok(facts) => view(&facts, now),
                Err(refusal) => {
                    savepoint.rollback().await.map_err(unavailable)?;
                    return Ok(Err(refusal.code()));
                }
            }
        }
    };
    if fresh {
        // Creates have always checked the body. Moves and controls replay by key.
        let digest = if outcome == UPSERTED {
            None
        } else {
            key.digest
        };
        key.record(&mut savepoint, owner, conversation, &timer, digest)
            .await?;
    }
    audit(
        &mut savepoint,
        owner,
        conversation,
        run,
        caller.generation,
        key.operation,
        Some(namespace),
        key.request,
        if changed { outcome } else { "replayed" },
    )
    .await?;
    savepoint.commit().await.map_err(unavailable)?;
    Ok(Ok(AgentTimerReceipt { changed, timer }))
}
/// Commit the settled step, or only the refusal's audit row.
async fn finish(
    mut tx: Transaction<'_, Sqlite>,
    settled: Step<AgentTimerReceipt>,
    caller: &Caller,
    conversation: &ConversationId,
    run: Option<&str>,
    key: &MutationKey<'_>,
) -> R<AgentTimerReceipt> {
    match settled {
        Ok(receipt) => {
            tx.commit().await.map_err(unavailable)?;
            Ok(receipt)
        }
        Err(code) => {
            audit(
                &mut tx,
                &caller.owner,
                conversation,
                run,
                caller.generation,
                key.operation,
                Some(key.target),
                key.request,
                code,
            )
            .await?;
            tx.commit().await.map_err(unavailable)?;
            Err(ResourceError::Conflict(code))
        }
    }
}

/// Live, hourly and daily caps of one new agent timer. The daily cap counts
/// every agent create of the last 24 hours (fired, cancelled and live alike);
/// upserts that moved a timer count only toward the hourly cap.
async fn create_caps(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    now: i64,
    defaults: orkestr_v2_contracts::AgentTimerDailyCaps,
) -> Step<()> {
    let live = agent_timers_live(tx, owner, conversation)
        .await
        .map_err(|r| r.code())?;
    if live >= AGENT_TIMER_ACTIVE_MAX {
        return Err("agent_timer_limit_reached");
    }
    hourly_cap(tx, owner, conversation, now).await?;
    if let Some(max) = daily_cap(tx, owner, conversation, defaults)
        .await
        .map_err(|_| "agent_timer_unavailable")?
    {
        let today = agent_timers_created_since(tx, owner, conversation, now - 86_400_000)
            .await
            .map_err(|r| r.code())?;
        if today >= max {
            return Err("agent_timer_daily_limit");
        }
    }
    Ok(())
}
/// Creates plus moving upserts of the last hour.
async fn hourly_cap(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    now: i64,
) -> Step<()> {
    let created = agent_timers_created_since(tx, owner, conversation, now - 3_600_000)
        .await
        .map_err(|r| r.code())?;
    let moved: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_timer_audit WHERE owner_id=? AND conversation_id=? AND operation='create' AND outcome=? AND at_ms>?")
        .bind(owner.to_string()).bind(conversation.to_string()).bind(UPSERTED).bind(now - 3_600_000)
        .fetch_one(&mut **tx).await.map_err(|_| "agent_timer_unavailable")?;
    if created + moved >= AGENT_TIMER_HOURLY_CREATES_MAX {
        return Err("agent_timer_rate_limited");
    }
    Ok(())
}

impl Store {
    /// Validate the grant in a deferred read transaction. With `write`, the
    /// returned transaction is a fresh IMMEDIATE one that re-validated the
    /// grant, so an invalid grant can never take the write lock.
    async fn agent_timer_scope(
        &self,
        grant: &str,
        conversation: &ConversationId,
        write: bool,
    ) -> R<(Transaction<'_, Sqlite>, Caller)> {
        if self.authority.is_some() || !hex64(grant) {
            return Err(ResourceError::Unauthorized);
        }
        if conversation.0.is_nil() {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let caller = caller_in(&mut tx, grant, conversation).await?;
        if !write {
            return Ok((tx, caller));
        }
        // Over the refusal budget: refuse without any write.
        let refused: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_timer_audit WHERE conversation_id=? AND outcome NOT IN ('accepted','replayed','upserted') AND at_ms>?")
            .bind(conversation.to_string()).bind(now_ms() - 600_000)
            .fetch_one(&mut *tx).await.map_err(unavailable)?;
        if refused >= AGENT_TIMER_REFUSALS_MAX {
            return Err(ResourceError::Conflict("agent_timer_rate_limited"));
        }
        tx.commit().await.map_err(unavailable)?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(unavailable)?;
        let caller = caller_in(&mut tx, grant, conversation).await?;
        Ok((tx, caller))
    }

    /// Every timer of the grant's conversation. Needs a running Deep turn.
    pub async fn agent_timers(
        &self,
        grant: &str,
        conversation: &ConversationId,
    ) -> R<AgentTimerList> {
        let (mut tx, caller) = self.agent_timer_scope(grant, conversation, false).await?;
        if running_deep(&mut tx, &caller.owner, conversation)
            .await?
            .is_none()
        {
            return Err(ResourceError::Conflict("agent_timer_no_running_turn"));
        }
        let now = store_clock(&mut tx)
            .await
            .map_err(|_| ResourceError::Unavailable)?;
        let facts = agent_timer_list(&mut tx, &caller.owner, conversation)
            .await
            .map_err(|r| ResourceError::Conflict(r.code()))?;
        tx.commit().await.map_err(unavailable)?;
        Ok(AgentTimerList {
            conversation_id: conversation.clone(),
            timers: facts.iter().map(|f| view(f, now)).collect(),
        })
    }

    /// Create and enable one timer in the grant's conversation (or replay the
    /// same request key with the same body).
    pub async fn create_agent_timer(
        &self,
        grant: &str,
        conversation: &ConversationId,
        request: &AgentTimerCreate,
    ) -> R<AgentTimerReceipt> {
        if !request.is_valid() {
            return Err(ResourceError::Invalid);
        }
        let digest = request_digest(request)?;
        let (mut tx, caller) = self.agent_timer_scope(grant, conversation, true).await?;
        let owner = caller.owner.clone();
        let namespace = agent_namespace(&owner, conversation, &request.request_key);
        let key = MutationKey {
            operation: "create",
            target: namespace,
            request: &request.request_key,
            digest: Some(&digest),
        };
        let running = running_deep(&mut tx, &owner, conversation).await?;
        let run = running.as_ref().map(|(run, _)| run.clone());
        let mut savepoint = tx.begin().await.map_err(unavailable)?;
        let step: Step<Mutation> = async {
            let (run, input) = running
                .as_ref()
                .map(|(run, input)| (run.as_str(), input.as_str()))
                .ok_or("agent_timer_no_running_turn")?;
            if unavailable_conversation(&mut savepoint, &owner, &conversation.to_string())
                .await
                .map_err(|_| "agent_timer_unavailable")?
            {
                return Err("agent_timer_conversation_unavailable");
            }
            if let Some(replay) = key.replay(&mut savepoint, &owner, conversation).await? {
                return Ok(replay);
            }
            let prior: Option<String> = sqlx::query_scalar("SELECT request_digest FROM agent_timers WHERE owner_id=? AND conversation_id=? AND request_key=?")
                .bind(owner.to_string()).bind(conversation.to_string()).bind(&request.request_key)
                .fetch_optional(&mut *savepoint).await.map_err(|_| "agent_timer_unavailable")?;
            match prior {
                Some(prior) if prior == digest => return Ok(Mutation::LegacyReplay(namespace)),
                Some(_) => return Err("agent_timer_conflict"),
                None => {}
            }
            // Chain cap: a turn a timer started may control timers (a check
            // timer pauses itself) and create one-shot timers (meeting
            // reminders), but never a recurring one, so nothing a timer
            // creates can keep running by itself; one-shots stay under the
            // hourly and daily caps.
            if matches!(request.schedule, AgentTimerSchedule::Calendar { .. })
                && timer_started(&mut savepoint, input).await?
            {
                return Err("agent_timer_timer_turn");
            }
            let now = store_clock(&mut savepoint)
                .await
                .map_err(|_| "agent_timer_unavailable")?;
            create_caps(&mut savepoint, &owner, conversation, now, self.agent_timer_daily).await?;
            let schedule = agent_schedule(&request.schedule, now).map_err(|r| r.code())?;
            agent_timer_create(
                &mut savepoint,
                &owner,
                conversation,
                &AgentTimerNew {
                    namespace,
                    label: request.label.trim(),
                    schedule,
                    instruction: instruction(request.label.trim(), &request.text),
                    request_key: &request.request_key,
                    request_digest: &digest,
                    run_id: run,
                    grant_generation: caller.generation,
                },
            )
            .await
            .map(|changed| Mutation::fresh(namespace, changed, "accepted"))
            .map_err(|r| r.code())
        }
        .await;
        let settled = settle(savepoint, step, &caller, conversation, run.as_deref(), &key).await?;
        finish(tx, settled, &caller, conversation, run.as_deref(), &key).await
    }

    /// Upsert (`agent_timer.py upsert`): move the newest enabled or fired
    /// one-shot agent timer of the grant's conversation with the same label
    /// to the new schedule and text, or create one when there is none. A
    /// move is not a create: it never counts toward the daily cap (it does
    /// toward the hourly one, and re-arming a fired one-shot toward the live
    /// timer cap). Same request key: a replay.
    pub async fn upsert_agent_timer(
        &self,
        grant: &str,
        conversation: &ConversationId,
        request: &AgentTimerCreate,
    ) -> R<AgentTimerReceipt> {
        if !request.is_valid() {
            return Err(ResourceError::Invalid);
        }
        let digest = request_digest(request)?;
        let (mut tx, caller) = self.agent_timer_scope(grant, conversation, true).await?;
        let owner = caller.owner.clone();
        let fresh = agent_namespace(&owner, conversation, &request.request_key);
        let key = MutationKey {
            operation: "create",
            target: fresh,
            request: &request.request_key,
            digest: Some(&digest),
        };
        let running = running_deep(&mut tx, &owner, conversation).await?;
        let run = running.as_ref().map(|(run, _)| run.clone());
        let mut savepoint = tx.begin().await.map_err(unavailable)?;
        let step: Step<Mutation> = async {
            let (run, input) = running
                .as_ref()
                .map(|(run, input)| (run.as_str(), input.as_str()))
                .ok_or("agent_timer_no_running_turn")?;
            if unavailable_conversation(&mut savepoint, &owner, &conversation.to_string())
                .await
                .map_err(|_| "agent_timer_unavailable")?
            {
                return Err("agent_timer_conversation_unavailable");
            }
            if let Some(replay) = key.replay(&mut savepoint, &owner, conversation).await? {
                return Ok(replay);
            }
            // Legacy replays used the create provenance or moving-upsert audit.
            let prior: Option<String> = sqlx::query_scalar("SELECT request_digest FROM agent_timers WHERE owner_id=? AND conversation_id=? AND request_key=?")
                .bind(owner.to_string()).bind(conversation.to_string()).bind(&request.request_key)
                .fetch_optional(&mut *savepoint).await.map_err(|_| "agent_timer_unavailable")?;
            match prior {
                Some(prior) if prior == digest => return Ok(Mutation::LegacyReplay(fresh)),
                Some(_) => return Err("agent_timer_conflict"),
                None => {}
            }
            let moved: Option<String> = sqlx::query_scalar("SELECT namespace FROM agent_timer_audit WHERE owner_id=? AND conversation_id=? AND operation='create' AND request_key=? AND outcome=? ORDER BY row_sequence DESC LIMIT 1")
                .bind(owner.to_string()).bind(conversation.to_string()).bind(&request.request_key).bind(UPSERTED)
                .fetch_optional(&mut *savepoint).await.map_err(|_| "agent_timer_unavailable")?;
            if let Some(namespace) = moved {
                let namespace = Uuid::parse_str(&namespace).map_err(|_| "agent_timer_unavailable")?;
                return Ok(Mutation::LegacyReplay(namespace));
            }
            // Same chain cap as create: a timer turn never sets a recurring rule.
            if matches!(request.schedule, AgentTimerSchedule::Calendar { .. })
                && timer_started(&mut savepoint, input).await?
            {
                return Err("agent_timer_timer_turn");
            }
            let now = store_clock(&mut savepoint)
                .await
                .map_err(|_| "agent_timer_unavailable")?;
            let schedule = agent_schedule(&request.schedule, now).map_err(|r| r.code())?;
            let label = request.label.trim();
            let Some((namespace, state, stored)) =
                agent_timer_by_label(&mut savepoint, &owner, conversation, label)
                    .await
                    .map_err(|r| r.code())?
            else {
                let text = instruction(label, &request.text);
                create_caps(&mut savepoint, &owner, conversation, now, self.agent_timer_daily)
                    .await?;
                let changed = agent_timer_create(
                    &mut savepoint,
                    &owner,
                    conversation,
                    &AgentTimerNew {
                        namespace: fresh,
                        label,
                        schedule,
                        instruction: text,
                        request_key: &request.request_key,
                        request_digest: &digest,
                        run_id: run,
                        grant_generation: caller.generation,
                    },
                )
                .await
                .map_err(|r| r.code())?;
                return Ok(Mutation::fresh(fresh, changed, "accepted"));
            };
            // Arming a fired one-shot again adds a live timer.
            if state == TimerState::Exhausted
                && agent_timers_live(&mut savepoint, &owner, conversation)
                    .await
                    .map_err(|r| r.code())?
                    >= AGENT_TIMER_ACTIVE_MAX
            {
                return Err("agent_timer_limit_reached");
            }
            // The timer keeps its own label (and so its attribution line).
            let text = instruction(&stored, &request.text);
            let changed = agent_timer_reschedule(
                &mut savepoint,
                &owner,
                conversation,
                AgentTimerEdit {
                    namespace,
                    label: &stored,
                    schedule: &schedule,
                    instruction: &text,
                    request_key: &request.request_key,
                    run_id: run,
                },
            )
            .await
            .map_err(|r| r.code())?;
            if changed {
                hourly_cap(&mut savepoint, &owner, conversation, now).await?;
            }
            Ok(Mutation::fresh(namespace, changed, UPSERTED))
        }
        .await;
        let settled = settle(savepoint, step, &caller, conversation, run.as_deref(), &key).await?;
        let receipt = finish(tx, settled, &caller, conversation, run.as_deref(), &key).await?;
        self.changes.wake_inbox(conversation);
        Ok(receipt)
    }

    /// Cancel, pause, resume or skip the next run of one timer of the grant's
    /// conversation. Any other conversation's timer is not found.
    pub async fn control_agent_timer(
        &self,
        grant: &str,
        conversation: &ConversationId,
        namespace: Uuid,
        request: &AgentTimerControl,
    ) -> R<AgentTimerReceipt> {
        if !request.is_valid() || namespace.is_nil() {
            return Err(ResourceError::Invalid);
        }
        let operation = request.operation.text();
        let key = MutationKey {
            operation,
            target: namespace,
            request: &request.request_key,
            digest: None,
        };
        let (mut tx, caller) = self.agent_timer_scope(grant, conversation, true).await?;
        let owner = caller.owner.clone();
        let run = running_deep(&mut tx, &owner, conversation)
            .await?
            .map(|(run, _)| run);
        let mut savepoint = tx.begin().await.map_err(unavailable)?;
        let step: Step<Mutation> = async {
            run.as_deref().ok_or("agent_timer_no_running_turn")?;
            if unavailable_conversation(&mut savepoint, &owner, &conversation.to_string())
                .await
                .map_err(|_| "agent_timer_unavailable")?
            {
                return Err("agent_timer_conversation_unavailable");
            }
            if let Some(replay) = key.replay(&mut savepoint, &owner, conversation).await? {
                return Ok(replay);
            }
            // Legacy control receipts have an audit key but no snapshot.
            let done: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_timer_audit WHERE owner_id=? AND conversation_id=? AND namespace=? AND operation=? AND request_key=? AND outcome='accepted'")
                .bind(owner.to_string()).bind(conversation.to_string()).bind(namespace.to_string())
                .bind(request.operation.text()).bind(&request.request_key)
                .fetch_one(&mut *savepoint).await.map_err(|_| "agent_timer_unavailable")?;
            if done != 0 {
                return Ok(Mutation::LegacyReplay(namespace));
            }
            agent_timer_control(
                &mut savepoint,
                &owner,
                conversation,
                namespace,
                request.operation,
                request.until_ms,
                &request.request_key,
            )
            .await
            .map(|changed| Mutation::fresh(namespace, changed, "accepted"))
            .map_err(|r| r.code())
        }
        .await;
        let settled = settle(savepoint, step, &caller, conversation, run.as_deref(), &key).await?;
        let receipt = finish(tx, settled, &caller, conversation, run.as_deref(), &key).await?;
        self.changes.wake_inbox(conversation);
        Ok(receipt)
    }

    /// Owner diagnostics: the audit rows of one conversation, newest first.
    pub async fn agent_timer_audit_outcomes(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> R<Vec<(String, String)>> {
        sqlx::query_as("SELECT operation,outcome FROM agent_timer_audit WHERE owner_id=? AND conversation_id=? ORDER BY row_sequence DESC LIMIT 100")
            .bind(owner.to_string()).bind(conversation.to_string())
            .fetch_all(&self.pool).await.map_err(unavailable)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod discovery_tests;
