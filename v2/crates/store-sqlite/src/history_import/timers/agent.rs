//! Timer steps for the agent-facing timer tool (TASK-52). Each runs inside a
//! write transaction the caller already authorized for exactly one owner and
//! one conversation (`production_runtime::agent_timers`): the conversation is
//! the grant's, never a request field. Only timers mapped to that
//! conversation are visible or controllable; any other namespace reads as
//! not found. Nothing here stops, rolls back or re-homes a timer, and every
//! step reuses the owner path's own transitions (import, mapping, durable
//! enable, disable, policy pause), so the scheduler treats agent timers like
//! any other.
use super::authority::{enable_durable_in, store_clock, DurableTimerEnable};
use super::calendar_timer::{preview_schedule, CALENDAR_SOURCE};
use super::instruction_update;
use super::policy::{read_in, write_in, TimerPolicy, FOREVER_MS};
use super::target::{import_for_in, listings_in};
use super::*;
use orkestr_v2_contracts::{
    AgentTimerOperation, AgentTimerSchedule, AGENT_TIMER_MAX_HORIZON_MS, AGENT_TIMER_MAX_PAUSE_MS,
    AGENT_TIMER_MIN_INTERVAL_MS, AGENT_TIMER_MIN_LEAD_MS,
};

/// `source_thread_id` of a timer created through the agent tool.
pub const AGENT_SOURCE_THREAD: &str = "orkestr:agent";

/// Why a schedule or step was refused, as a stable code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTimerRefusal {
    TooSoon,
    TooFar,
    TooFrequent,
    InvalidSchedule,
    NotFound,
    Conflict,
    NotRunning,
    SkipOnce,
    PauseInvalid,
    Ended,
    Dormant,
    OwnerPaused,
    OwnerStopped,
    /// An upsert would fence an unfinished run by issuing a new generation.
    Busy,
    Unavailable,
}
impl AgentTimerRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::TooSoon => "agent_timer_too_soon",
            Self::TooFar => "agent_timer_too_far",
            Self::TooFrequent => "agent_timer_too_frequent",
            Self::InvalidSchedule => "agent_timer_invalid_schedule",
            Self::NotFound => "agent_timer_not_found",
            Self::Conflict => "agent_timer_conflict",
            Self::NotRunning => "agent_timer_not_running",
            Self::SkipOnce => "agent_timer_skip_once",
            Self::PauseInvalid => "agent_timer_pause_invalid",
            Self::Ended => "agent_timer_ended",
            Self::Dormant => "agent_timer_dormant",
            Self::OwnerPaused => "agent_timer_owner_paused",
            Self::OwnerStopped => "agent_timer_owner_stopped",
            Self::Busy => "agent_timer_busy",
            Self::Unavailable => "agent_timer_unavailable",
        }
    }
}
impl From<HistoryError> for AgentTimerRefusal {
    fn from(error: HistoryError) -> Self {
        match error {
            HistoryError::Invalid => Self::InvalidSchedule,
            HistoryError::NotFound => Self::NotFound,
            HistoryError::Conflict => Self::Conflict,
            HistoryError::Unauthorized | HistoryError::Unavailable => Self::Unavailable,
        }
    }
}
type Step<T> = std::result::Result<T, AgentTimerRefusal>;

fn db(error: sqlx::Error) -> AgentTimerRefusal {
    crate::store_diagnostics::unavailable(&error, concat!(module_path!(), "::db"));
    AgentTimerRefusal::Unavailable
}

/// One timer of the conversation as the agent sees it.
#[derive(Debug, Clone)]
pub struct AgentTimerFacts {
    pub listing: TimerListing,
    pub created_by_agent: bool,
}

/// The schedule an agent asked for, with its caps applied: a one-shot run at
/// least `AGENT_TIMER_MIN_LEAD_MS` and at most the horizon ahead; a calendar
/// rule whose upcoming runs are never closer than the minimum interval.
pub(crate) fn agent_schedule(value: &AgentTimerSchedule, now_ms: i64) -> Step<TimerSchedule> {
    match value {
        AgentTimerSchedule::Once { due_ms } => {
            if *due_ms < now_ms.saturating_add(AGENT_TIMER_MIN_LEAD_MS) {
                Err(AgentTimerRefusal::TooSoon)
            } else if *due_ms > now_ms.saturating_add(AGENT_TIMER_MAX_HORIZON_MS) {
                Err(AgentTimerRefusal::TooFar)
            } else {
                Ok(TimerSchedule::Once { due_ms: *due_ms })
            }
        }
        AgentTimerSchedule::Calendar { .. } => {
            let rule = value
                .calendar_rule()
                .ok_or(AgentTimerRefusal::InvalidSchedule)?
                .normalized()
                .map_err(|_| AgentTimerRefusal::InvalidSchedule)?;
            let schedule = TimerSchedule::Calendar(rule);
            let upcoming = preview_schedule(&schedule, now_ms, 20)
                .map_err(|_| AgentTimerRefusal::InvalidSchedule)?;
            if upcoming.is_empty() {
                return Err(AgentTimerRefusal::InvalidSchedule);
            }
            if runs_too_close(&upcoming) {
                return Err(AgentTimerRefusal::TooFrequent);
            }
            Ok(schedule)
        }
    }
}

/// Whether two consecutive runs (ascending epoch ms) are closer than
/// `AGENT_TIMER_MIN_INTERVAL_MS`; a gap of exactly the minimum is allowed.
pub(crate) fn runs_too_close(upcoming: &[i64]) -> bool {
    upcoming
        .windows(2)
        .any(|pair| pair[1] - pair[0] < AGENT_TIMER_MIN_INTERVAL_MS)
}

/// The namespace an agent request maps to: derived, so a replay of the same
/// key in the same conversation always names the same timer.
pub(crate) fn agent_namespace(owner: &OwnerId, conversation: &ConversationId, key: &str) -> Uuid {
    let digest = Sha256::digest(
        serde_json::json!([
            "orkestr.agent-timer.namespace.v1",
            owner.to_string(),
            conversation.to_string(),
            key
        ])
        .to_string()
        .as_bytes(),
    );
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// Every timer of the conversation (owner-created, imported and agent-created).
pub(crate) async fn agent_timer_list(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
) -> Step<Vec<AgentTimerFacts>> {
    let listings = listings_in(tx, owner, conversation).await?;
    let mut result = Vec::with_capacity(listings.len());
    for listing in listings {
        let created: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM agent_timers WHERE owner_id=? AND namespace=? AND conversation_id=?",
        )
        .bind(owner.to_string())
        .bind(listing.detail.receipt.namespace.to_string())
        .bind(conversation.to_string())
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        result.push(AgentTimerFacts {
            listing,
            created_by_agent: created == 1,
        });
    }
    Ok(result)
}

/// One timer of exactly this conversation, else `NotFound` (another
/// conversation's or owner's timer is indistinguishable from none).
pub(crate) async fn agent_timer_one(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    namespace: Uuid,
) -> Step<AgentTimerFacts> {
    agent_timer_list(tx, owner, conversation)
        .await?
        .into_iter()
        .find(|t| t.listing.detail.receipt.namespace == namespace)
        .ok_or(AgentTimerRefusal::NotFound)
}

pub(crate) struct AgentTimerNew<'a> {
    pub namespace: Uuid,
    pub label: &'a str,
    pub schedule: TimerSchedule,
    /// The exact instruction every run receives (attribution included).
    pub instruction: String,
    pub request_key: &'a str,
    pub request_digest: &'a str,
    pub run_id: &'a str,
    pub grant_generation: i64,
}

/// Create and enable one timer in this conversation, or replay it. Returns
/// whether anything changed. The timer is mapped to the conversation
/// immutably and enabled under a durable grant there, exactly like an owner
/// calendar timer; it can never run in another conversation.
pub(crate) async fn agent_timer_create(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    new: &AgentTimerNew<'_>,
) -> Step<bool> {
    let prior: Option<(String, String)> = sqlx::query_as(
        "SELECT namespace,request_digest FROM agent_timers WHERE owner_id=? AND conversation_id=? AND request_key=?",
    )
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(new.request_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    if let Some((namespace, digest)) = prior {
        return if namespace == new.namespace.to_string() && digest == new.request_digest {
            Ok(false)
        } else {
            Err(AgentTimerRefusal::Conflict)
        };
    }
    let revoked = super::input::stop_revoked("t.owner_id", "t.conversation_id", "g.stop_sequence");
    let stopped: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM agent_timers a
         JOIN dormant_timers t ON t.owner_id=a.owner_id AND t.namespace=a.namespace
         JOIN dormant_timer_targets target ON target.owner_id=t.owner_id AND target.namespace=t.namespace
         LEFT JOIN dormant_timer_input_guards g ON g.owner_id=t.owner_id AND g.namespace=t.namespace
            AND g.generation=t.generation AND g.conversation_id=t.conversation_id
         WHERE a.owner_id=? AND a.conversation_id=? AND t.conversation_id=a.conversation_id
           AND lower(trim(target.label))=lower(?)
           AND (t.state='stopped' OR (t.state IN ('enabled','exhausted') AND {revoked})))"
    ))
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(new.label)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if stopped {
        return Err(AgentTimerRefusal::OwnerStopped);
    }
    let now_ms = store_clock(tx).await?;
    let receipt = import_for_in(
        tx,
        owner,
        &TimerImportRequest {
            namespace: new.namespace,
            source_namespace: CALENDAR_SOURCE.into(),
            source_timer_id: new.namespace.to_string(),
            source_enabled: false,
            schedule: new.schedule.clone(),
        },
        &TimerTarget {
            conversation_id: conversation.clone(),
            label: new.label.to_owned(),
            source_thread_id: AGENT_SOURCE_THREAD.into(),
        },
    )
    .await?;
    if receipt.state != TimerState::Paused || receipt.generation != 0 {
        // The derived namespace already names a timer that was used before.
        return Err(AgentTimerRefusal::Conflict);
    }
    enable_durable_in(
        tx,
        owner,
        &DurableTimerEnable {
            timer: TimerEnableRequest {
                namespace: new.namespace,
                expected_revision: receipt.revision,
                request_key: format!("agent-enable:{}", new.namespace),
                conversation_id: conversation.clone(),
            },
            instruction: new.instruction.clone(),
        },
        now_ms,
    )
    .await?;
    sqlx::query("INSERT INTO agent_timers(owner_id,namespace,conversation_id,request_key,request_digest,created_run_id,grant_generation,created_ms) VALUES(?,?,?,?,?,?,?,?)")
        .bind(owner.to_string()).bind(new.namespace.to_string()).bind(conversation.to_string())
        .bind(new.request_key).bind(new.request_digest).bind(new.run_id).bind(new.grant_generation).bind(now_ms)
        .execute(&mut **tx).await.map_err(db)?;
    Ok(true)
}

/// The timer an upsert with `label` moves: the newest agent-created timer
/// of this conversation with exactly that label (trimmed, case-insensitive)
/// that is enabled or a fired one-shot (exhausted). Cancelled (disabled),
/// stopped or rolled back timers are never revived; they stay the owner's.
/// Returns the namespace, state and the timer's own (stored) label.
pub(crate) async fn agent_timer_by_label(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    label: &str,
) -> Step<Option<(Uuid, TimerState, String)>> {
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT a.namespace,t.state,g.label FROM agent_timers a JOIN dormant_timers t ON t.owner_id=a.owner_id AND t.namespace=a.namespace JOIN dormant_timer_targets g ON g.owner_id=a.owner_id AND g.namespace=a.namespace WHERE a.owner_id=? AND a.conversation_id=? AND t.conversation_id=a.conversation_id AND lower(trim(g.label))=lower(?) AND t.state IN ('enabled','exhausted') ORDER BY t.state='enabled' DESC,a.created_ms DESC,a.rowid DESC LIMIT 1",
    )
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(label.trim())
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    match row {
        None => Ok(None),
        Some((namespace, state, label)) => Ok(Some((
            Uuid::parse_str(&namespace).map_err(|_| AgentTimerRefusal::Unavailable)?,
            TimerState::parse(&state).map_err(|_| AgentTimerRefusal::Unavailable)?,
            label,
        ))),
    }
}

/// Move one agent timer of this conversation (found by
/// `agent_timer_by_label`) to a new schedule and instruction. Returns whether
/// anything changed. No new timer and no new provenance row: an upsert is
/// not a create.
///
/// The instruction of a timer generation is immutable, and a new generation
/// fences every unfinished input of the old one (`ordinary_input_holds`), so:
/// - no owner Stop since the timer was enabled (a runtime, release-train or
///   operator Stop does not count, ORK-878) and the instruction is unchanged: the
///   schedule is edited in place in the same generation (a fired one-shot is
///   armed again). This is safe from the timer's own running turn.
/// - no owner Stop since then and a new instruction while one of the timer's runs
///   is still queued or running: the same in-place edit, and the new text is
///   recorded for this generation's next firing (`instruction_update`). That
///   admitted run is untouched. Unstarted old inputs are retired; a text-only
///   edit schedules one replacement through the existing timer supervisor.
/// - otherwise a current timer can be disabled, edited and enabled under a
///   new generation if none of its runs is unfinished.
/// An owner Stop requires the owner to restore authority before an agent edit.
pub(crate) async fn agent_timer_reschedule(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    namespace: Uuid,
    schedule: &TimerSchedule,
    instruction: &str,
    request_key: &str,
) -> Step<bool> {
    let now_ms = store_clock(tx).await?;
    let current = row(tx, owner, namespace).await?;
    let state = TimerState::parse(current.get("state"))?;
    if !matches!(state, TimerState::Enabled | TimerState::Exhausted)
        || current.get::<String, _>("source_namespace") != CALENDAR_SOURCE
        || current.get::<Option<String>, _>("dormant_reason").is_some()
        || current.get::<String, _>("conversation_id") != conversation.to_string()
    {
        return Err(AgentTimerRefusal::Ended);
    }
    let generation: i64 = current.get("generation");
    if !super::input::stop_current(tx, owner, namespace, generation, conversation).await? {
        return Err(AgentTimerRefusal::OwnerStopped);
    }
    let encoded = schedule::encode(schedule)?;
    let digest = super::timer_source_digest(&TimerImportRequest {
        namespace,
        source_namespace: CALENDAR_SOURCE.into(),
        source_timer_id: namespace.to_string(),
        source_enabled: false,
        schedule: schedule.clone(),
    })?;
    let authority: Option<String> = sqlx::query_scalar(
        "SELECT instruction FROM durable_timer_authorities WHERE owner_id=? AND namespace=? AND generation=?",
    )
    .bind(owner.to_string())
    .bind(namespace.to_string())
    .bind(generation)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    // Runs of this timer still in progress, in any generation. A held firing
    // (an owner Stop, a retirement, a cancelled claim) never runs again, so it
    // is not in progress: counting it made the timer busy for good (ORK-795).
    // It stays held; a new generation never releases or re-runs it.
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM dormant_timer_inputs i JOIN reasoning_inbox r ON r.event_id=i.event_id WHERE i.owner_id=? AND i.namespace=? AND r.state IN ('queued','claimed') AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)")
        .bind(owner.to_string()).bind(namespace.to_string())
        .fetch_one(&mut **tx).await.map_err(db)?;
    let running: i64 = sqlx::query_scalar("SELECT count(*) FROM dormant_timer_inputs i JOIN production_runs r ON r.message_id=i.message_id WHERE i.owner_id=? AND i.namespace=? AND r.state IN ('starting','running')")
        .bind(owner.to_string()).bind(namespace.to_string())
        .fetch_one(&mut **tx).await.map_err(db)?;
    let unfinished = queued != 0 || running != 0;
    let has_authority = authority.is_some();
    let current_text = match authority {
        Some(text) => {
            Some(instruction_update::effective_in(tx, owner, namespace, generation, text).await?)
        }
        None => None,
    };
    let same_instruction = current_text.as_deref() == Some(instruction);
    if same_instruction || (unfinished && has_authority) {
        let schedule_unchanged =
            state == TimerState::Enabled && current.get::<String, _>("schedule_json") == encoded;
        if same_instruction && schedule_unchanged {
            return Ok(false);
        }
        let revision = revision(current.get("revision"))?;
        let retired =
            replacement::retire_queued_in(tx, owner, namespace, generation, revision, now_ms)
                .await?;
        if !same_instruction {
            instruction_update::record_in(
                tx,
                owner,
                namespace,
                generation,
                request_key,
                instruction,
                now_ms,
            )
            .await?;
        }
        if schedule_unchanged {
            // A queued occurrence gets one replacement with current text. If
            // none was queued, preserve the already planned calendar slot.
            let replacement_due = if retired > 0 {
                Some(
                    replacement::replacement_due_in(tx, owner, namespace, generation, now_ms)
                        .await?,
                )
            } else {
                None
            };
            sqlx::query("UPDATE dormant_timers SET revision=?,next_due_ms=COALESCE(?,next_due_ms) WHERE owner_id=? AND namespace=? AND generation=?")
                .bind(revision).bind(replacement_due).bind(owner.to_string()).bind(namespace.to_string()).bind(generation)
                .execute(&mut **tx).await.map_err(db)?;
            return Ok(true);
        }
        let fired = policy_pause::last_fired(tx, owner, namespace).await?;
        let natural = schedule::next_for_after(schedule, namespace, now_ms, fired)?;
        let next = policy_pause::adjust_next(
            tx,
            owner,
            namespace,
            schedule,
            &conversation.to_string(),
            fired,
            natural,
        )
        .await?;
        sqlx::query("UPDATE dormant_timers SET state='enabled',schedule_json=?,source_digest=?,revision=?,next_due_ms=? WHERE owner_id=? AND namespace=? AND generation=?")
            .bind(&encoded).bind(&digest).bind(revision).bind(next)
            .bind(owner.to_string()).bind(namespace.to_string()).bind(generation)
            .execute(&mut **tx).await.map_err(db)?;
        return Ok(true);
    }
    // A new generation: never while one of this timer's runs is unfinished.
    if unfinished {
        return Err(AgentTimerRefusal::Busy);
    }
    let key = &hash(&format!("{namespace}:{request_key}"))[..40];
    let disabled = super::control::control_in_transaction(
        tx,
        owner,
        &TimerControlRequest {
            namespace,
            expected_revision: current.get("revision"),
            request_key: format!("agent-upsert-off:{key}"),
            action: TimerControl::Disable,
        },
    )
    .await?;
    let revision = revision(disabled.revision)?;
    sqlx::query("UPDATE dormant_timers SET schedule_json=?,source_digest=?,revision=? WHERE owner_id=? AND namespace=? AND state='disabled'")
        .bind(&encoded).bind(&digest).bind(revision)
        .bind(owner.to_string()).bind(namespace.to_string())
        .execute(&mut **tx).await.map_err(db)?;
    enable_durable_in(
        tx,
        owner,
        &DurableTimerEnable {
            timer: TimerEnableRequest {
                namespace,
                expected_revision: revision,
                request_key: format!("agent-upsert:{key}"),
                conversation_id: conversation.clone(),
            },
            instruction: instruction.to_owned(),
        },
        now_ms,
    )
    .await?;
    Ok(true)
}

/// Live agent-created timers of the conversation (enabled or paused).
pub(crate) async fn agent_timers_live(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
) -> Step<i64> {
    sqlx::query_scalar("SELECT count(*) FROM agent_timers a JOIN dormant_timers t ON t.owner_id=a.owner_id AND t.namespace=a.namespace WHERE a.owner_id=? AND a.conversation_id=? AND t.state IN ('enabled','paused')")
        .bind(owner.to_string()).bind(conversation.to_string())
        .fetch_one(&mut **tx).await.map_err(db)
}

/// Agent-created timers of the conversation since `since_ms`.
pub(crate) async fn agent_timers_created_since(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    since_ms: i64,
) -> Step<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM agent_timers WHERE owner_id=? AND conversation_id=? AND created_ms>?",
    )
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(since_ms)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)
}

fn paused(policy: &TimerPolicy, now_ms: i64) -> bool {
    policy.pause_until_ms.is_some_and(|until| until > now_ms)
}

/// Cancel (disable), pause, resume or skip the next run of one timer of this
/// conversation. Returns whether anything changed; a repeat of a step already
/// in effect changes nothing. Stop and rollback stay owner-only.
pub(crate) async fn agent_timer_control(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    namespace: Uuid,
    operation: AgentTimerOperation,
    until_ms: Option<i64>,
    request_key: &str,
) -> Step<bool> {
    let facts = agent_timer_one(tx, owner, conversation, namespace).await?;
    let receipt = &facts.listing.detail.receipt;
    // A dormant import was never enabled in V2: V1 may still own and run it
    // (no handoff yet), so a V2-side change would not stop anything there.
    if receipt.state == TimerState::Paused {
        return Err(AgentTimerRefusal::Dormant);
    }
    let now_ms = store_clock(tx).await?;
    let live = receipt.state == TimerState::Enabled;
    match operation {
        AgentTimerOperation::Cancel => {
            if !live {
                return Ok(false);
            }
            if facts.created_by_agent
                && !super::input::stop_current(
                    tx,
                    owner,
                    namespace,
                    receipt.generation,
                    conversation,
                )
                .await?
            {
                return Err(AgentTimerRefusal::OwnerStopped);
            }
            super::control::control_in_transaction(
                tx,
                owner,
                &TimerControlRequest {
                    namespace,
                    expected_revision: receipt.revision,
                    request_key: format!("agent-cancel:{request_key}"),
                    action: TimerControl::Disable,
                },
            )
            .await?;
            Ok(true)
        }
        AgentTimerOperation::Pause => {
            if !live {
                return Err(AgentTimerRefusal::Ended);
            }
            let until = until_ms.unwrap_or(now_ms.saturating_add(AGENT_TIMER_MAX_PAUSE_MS));
            if until <= now_ms || until > now_ms.saturating_add(AGENT_TIMER_MAX_PAUSE_MS) {
                return Err(AgentTimerRefusal::PauseInvalid);
            }
            let policy = read_in(tx, owner, namespace).await?;
            if policy.pause_until_ms == Some(until) {
                return Ok(false);
            }
            if policy.pause_until_ms.is_some_and(|u| u >= FOREVER_MS) {
                // Replacing an owner's indefinite pause would end it.
                return Err(AgentTimerRefusal::OwnerPaused);
            }
            write_in(tx, owner, namespace, None, now_ms, |u, _| {
                u.pause_until_ms = Some(until)
            })
            .await?;
            Ok(true)
        }
        AgentTimerOperation::Resume => {
            let policy = read_in(tx, owner, namespace).await?;
            if !paused(&policy, now_ms) {
                return Ok(false);
            }
            if policy.pause_until_ms.is_some_and(|u| u >= FOREVER_MS) {
                // An indefinite pause is the owner's; only the owner lifts it.
                return Err(AgentTimerRefusal::OwnerPaused);
            }
            write_in(tx, owner, namespace, None, now_ms, |u, _| {
                u.pause_until_ms = None
            })
            .await?;
            Ok(true)
        }
        AgentTimerOperation::SkipNext => {
            if matches!(facts.listing.detail.schedule, TimerSchedule::Once { .. }) {
                return Err(AgentTimerRefusal::SkipOnce);
            }
            let next = match (receipt.state, receipt.next_due_ms) {
                (TimerState::Enabled, Some(next)) if next < FOREVER_MS => next,
                _ => return Err(AgentTimerRefusal::NotRunning),
            };
            // Pausing until just after the next run drops exactly that run;
            // the scheduler then moves to the following one.
            let policy = read_in(tx, owner, namespace).await?;
            let until = next
                .saturating_add(1)
                .max(policy.pause_until_ms.unwrap_or(0));
            if until > now_ms.saturating_add(AGENT_TIMER_MAX_HORIZON_MS) {
                return Err(AgentTimerRefusal::TooFar);
            }
            write_in(tx, owner, namespace, None, now_ms, |u, _| {
                u.pause_until_ms = Some(until)
            })
            .await?;
            Ok(true)
        }
    }
}
