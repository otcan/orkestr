//! Row mappers and loaders shared by commands and queries. A row that does
//! not map to a valid contract value is `Unavailable`, never guessed.
use super::{task_wait_label::task_wait_label, *};
use sqlx::{sqlite::SqliteRow, Row};

/// The facts a task's display state is derived from (columns of `t`).
macro_rules! task_facts {
    () => {
        concat!("(SELECT count(*) FROM ledger_requests r WHERE r.task_id=t.id AND r.state IN ('open','response_received')) AS open_requests,
 EXISTS(SELECT 1 FROM ledger_continuations c WHERE c.task_id=t.id AND c.state='held' AND c.hold NOT IN ('paused','queue_full')) AS held_other,
 (SELECT p.state FROM ledger_task_runs l LEFT JOIN production_runs p ON p.id=l.run_id AND p.owner_id=l.owner_id
  WHERE l.task_id=t.id ORDER BY l.linked_ms DESC, l.rowid DESC LIMIT 1) AS run_state,", task_wait_label!(), " AS wait_label")
    };
}
/// Task columns plus the facts its display state is derived from, and its
/// open timed wait (ORK-896).
pub(super) const TASK_SELECT: &str = concat!(
    "SELECT t.*,",
    task_facts!(),
    ",(SELECT w.until_ms FROM ledger_dependencies w WHERE w.task_id=t.id AND w.kind='scheduled_time' AND w.state='waiting') AS next_check_ms,
 (SELECT w.timezone FROM ledger_dependencies w WHERE w.task_id=t.id AND w.kind='scheduled_time' AND w.state='waiting') AS next_check_timezone",
    " FROM ledger_tasks t"
);
/// Only what the display state needs (for counting many tasks).
pub(super) const DISPLAY_SELECT: &str = concat!(
    "SELECT t.lifecycle,t.control,",
    task_facts!(),
    " FROM ledger_tasks t"
);

fn get<'r, T>(row: &'r SqliteRow, column: &str) -> Result<T>
where
    T: sqlx::Decode<'r, Sqlite> + sqlx::Type<Sqlite>,
{
    row.try_get(column).map_err(unavailable)
}
fn uuid_of(value: &str) -> Result<Uuid> {
    Uuid::parse_str(value).map_err(unavailable)
}
fn id(row: &SqliteRow, column: &str) -> Result<Uuid> {
    uuid_of(&get::<String>(row, column)?)
}
fn optional_id(row: &SqliteRow, column: &str) -> Result<Option<Uuid>> {
    get::<Option<String>>(row, column)?
        .as_deref()
        .map(uuid_of)
        .transpose()
}
fn parsed<E>(row: &SqliteRow, column: &str, parse: fn(&str) -> Option<E>) -> Result<E> {
    parse(&get::<String>(row, column)?).ok_or(ResourceError::Unavailable)
}
fn optional<E>(row: &SqliteRow, column: &str, parse: fn(&str) -> Option<E>) -> Result<Option<E>> {
    get::<Option<String>>(row, column)?
        .map(|v| parse(&v).ok_or(ResourceError::Unavailable))
        .transpose()
}
fn json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(unavailable)
}

/// Display state, in this order: lifecycle, control, owner requests,
/// held recovery, observed run, recorded wait, run failure, planned, idle.
pub(super) fn display(
    lifecycle: TaskLifecycle,
    control: TaskControl,
    open_requests: i64,
    held_other: bool,
    run_state: Option<&str>,
    has_wait: bool,
) -> DisplayState {
    match lifecycle {
        TaskLifecycle::Completed => return DisplayState::Completed,
        TaskLifecycle::Cancelled => return DisplayState::Cancelled,
        _ => {}
    }
    if control == TaskControl::Paused {
        DisplayState::Paused
    } else if open_requests > 0 {
        DisplayState::NeedsYou
    } else if held_other {
        DisplayState::NeedsRecovery
    } else if matches!(run_state, Some("starting" | "running")) {
        DisplayState::Working
    } else if has_wait {
        DisplayState::Waiting
    } else if matches!(run_state, Some("failed" | "blocked")) {
        DisplayState::NeedsRecovery
    } else if lifecycle == TaskLifecycle::Planned {
        DisplayState::Planned
    } else {
        DisplayState::Idle
    }
}

/// The display state of a row of [`TASK_SELECT`] or [`DISPLAY_SELECT`].
pub(super) fn display_of(row: &SqliteRow) -> Result<DisplayState> {
    let run_state: Option<String> = get(row, "run_state")?;
    Ok(display(
        parsed(row, "lifecycle", TaskLifecycle::parse)?,
        parsed(row, "control", TaskControl::parse)?,
        get(row, "open_requests")?,
        get(row, "held_other")?,
        run_state.as_deref(),
        get::<Option<String>>(row, "wait_label")?.is_some(),
    ))
}

/// A row of [`TASK_SELECT`].
pub(super) fn task(row: &SqliteRow) -> Result<LedgerTask> {
    let lifecycle = parsed(row, "lifecycle", TaskLifecycle::parse)?;
    let control = parsed(row, "control", TaskControl::parse)?;
    let open_requests: i64 = get(row, "open_requests")?;
    let display = display_of(row)?;
    let priority: i64 = get(row, "priority")?;
    Ok(LedgerTask {
        id: LedgerTaskId(id(row, "id")?),
        short_ref: task_ref(get(row, "number")?),
        conversation_id: id(row, "conversation_id")?,
        task_key: get(row, "task_key")?,
        title: get(row, "title")?,
        outcome: get(row, "outcome")?,
        acceptance: get(row, "acceptance")?,
        lifecycle,
        control,
        paused_until_ms: get(row, "paused_until_ms")?,
        paused_by: optional(row, "paused_by", LedgerActor::parse)?,
        priority: u8::try_from(priority).map_err(unavailable)?,
        deadline_ms: get(row, "deadline_ms")?,
        deadline_timezone: get(row, "deadline_timezone")?,
        parent_task_id: optional_id(row, "parent_task_id")?.map(LedgerTaskId),
        checkpoint: get(row, "checkpoint")?,
        next_step: get(row, "next_step")?,
        completion: get::<Option<String>>(row, "completion")?
            .as_deref()
            .map(json)
            .transpose()?,
        revision: get(row, "revision")?,
        created_by: parsed(row, "created_by", LedgerActor::parse)?,
        created_ms: get(row, "created_ms")?,
        updated_ms: get(row, "updated_ms")?,
        display,
        waiting_for: if display == DisplayState::Waiting {
            get(row, "wait_label")?
        } else {
            None
        },
        open_requests: u32::try_from(open_requests).map_err(unavailable)?,
        next_check_ms: get(row, "next_check_ms")?,
        next_check_timezone: get(row, "next_check_timezone")?,
    })
}

/// A `ledger_requests` row; `answer` is loaded separately.
pub(super) fn request(row: &SqliteRow) -> Result<LedgerRequest> {
    let action = match (
        get::<Option<String>>(row, "action_digest")?,
        get::<Option<String>>(row, "action_summary")?,
    ) {
        (Some(digest), Some(summary)) => Some(ApprovalAction { digest, summary }),
        (None, None) => None,
        _ => return Err(ResourceError::Unavailable),
    };
    Ok(LedgerRequest {
        id: LedgerRequestId(id(row, "id")?),
        short_ref: request_ref(get(row, "number")?),
        conversation_id: id(row, "conversation_id")?,
        task_id: optional_id(row, "task_id")?.map(LedgerTaskId),
        request_key: get(row, "request_key")?,
        asked_by_coordinator: get::<Option<bool>>(row, "asked_by_coordinator")?.unwrap_or_default(),
        kind: parsed(row, "kind", RequestKind::parse)?,
        question: get(row, "question")?,
        context: get(row, "context")?,
        options: get::<Option<String>>(row, "options")?
            .as_deref()
            .map(json)
            .transpose()?
            .unwrap_or_default(),
        recommended: get(row, "recommended")?,
        after_answer: get(row, "after_answer")?,
        blocking: get(row, "blocking")?,
        action,
        state: parsed(row, "state", RequestState::parse)?,
        revision: get(row, "revision")?,
        delivery: parsed(row, "delivery", RequestDelivery::parse)?,
        opened_run_id: optional_id(row, "opened_run_id")?,
        expires_ms: get(row, "expires_ms")?,
        created_ms: get(row, "created_ms")?,
        updated_ms: get(row, "updated_ms")?,
        answer: None,
    })
}

pub(super) fn response(row: &SqliteRow) -> Result<LedgerResponse> {
    Ok(LedgerResponse {
        id: LedgerResponseId(id(row, "id")?),
        request_id: LedgerRequestId(id(row, "request_id")?),
        request_revision: get(row, "request_revision")?,
        actor: parsed(row, "actor", LedgerActor::parse)?,
        channel: parsed(row, "channel", LedgerChannel::parse)?,
        source_message_id: optional_id(row, "source_message_id")?,
        binding: optional(row, "binding", MessageBinding::parse)?,
        value: json(&get::<String>(row, "value")?)?,
        validation: parsed(row, "validation", ResponseValidation::parse)?,
        note: get(row, "note")?,
        created_ms: get(row, "created_ms")?,
    })
}

pub(super) fn continuation(row: &SqliteRow) -> Result<LedgerContinuation> {
    Ok(LedgerContinuation {
        id: LedgerContinuationId(id(row, "id")?),
        conversation_id: id(row, "conversation_id")?,
        task_id: optional_id(row, "task_id")?.map(LedgerTaskId),
        request_id: optional_id(row, "request_id")?.map(LedgerRequestId),
        response_id: optional_id(row, "response_id")?.map(LedgerResponseId),
        purpose: parsed(row, "purpose", ContinuationPurpose::parse)?,
        dedupe_key: get(row, "dedupe_key")?,
        state: parsed(row, "state", ContinuationState::parse)?,
        hold: optional(row, "hold", ContinuationHold::parse)?,
        message_id: optional_id(row, "message_id")?,
        run_id: optional_id(row, "run_id")?,
        created_ms: get(row, "created_ms")?,
        updated_ms: get(row, "updated_ms")?,
    })
}

pub(super) fn event(row: &SqliteRow) -> Result<LedgerEvent> {
    let coordinator = get::<Option<bool>>(row, "coordinator_actor")?.unwrap_or_default();
    Ok(LedgerEvent {
        sequence: get(row, "sequence")?,
        conversation_id: id(row, "conversation_id")?,
        entity: get(row, "entity")?,
        entity_id: id(row, "entity_id")?,
        entity_revision: get(row, "entity_revision")?,
        event: get(row, "event")?,
        actor: if coordinator {
            LedgerActor::Coordinator
        } else {
            parsed(row, "actor", LedgerActor::parse)?
        },
        channel: if coordinator {
            LedgerChannel::Coordinator
        } else {
            parsed(row, "channel", LedgerChannel::parse)?
        },
        command_id: get(row, "command_id")?,
        occurred_ms: get(row, "occurred_ms")?,
    })
}

pub(super) async fn load_task(c: &mut Conn, owner: &str, task: Uuid) -> Result<LedgerTask> {
    let row = sqlx::query(&format!("{TASK_SELECT} WHERE t.id=? AND t.owner_id=?"))
        .bind(task.to_string())
        .bind(owner)
        .fetch_optional(c)
        .await
        .map_err(unavailable)?
        .ok_or(ResourceError::NotFound)?;
    self::task(&row)
}

pub(super) async fn load_request(
    c: &mut Conn,
    owner: &str,
    request: Uuid,
) -> Result<LedgerRequest> {
    let row = sqlx::query("SELECT * FROM ledger_requests WHERE id=? AND owner_id=?")
        .bind(request.to_string())
        .bind(owner)
        .fetch_optional(c)
        .await
        .map_err(unavailable)?
        .ok_or(ResourceError::NotFound)?;
    self::request(&row)
}

pub(super) async fn load_response(
    c: &mut Conn,
    owner: &str,
    response: &str,
) -> Result<LedgerResponse> {
    let row = sqlx::query("SELECT * FROM ledger_responses WHERE id=? AND owner_id=?")
        .bind(response)
        .bind(owner)
        .fetch_optional(c)
        .await
        .map_err(unavailable)?
        .ok_or(ResourceError::Unavailable)?;
    self::response(&row)
}

/// Requests of these rows with their applied answers.
pub(super) async fn requests_with_answers(
    c: &mut Conn,
    owner: &str,
    rows: &[SqliteRow],
) -> Result<Vec<LedgerRequest>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut value = request(row)?;
        if let Some(answer) = get::<Option<String>>(row, "answer_response_id")? {
            value.answer = Some(load_response(&mut *c, owner, &answer).await?);
        }
        out.push(value);
    }
    Ok(out)
}

pub(super) fn ref_of_task(task: &LedgerTask) -> TaskRef {
    TaskRef {
        id: task.id,
        short_ref: task.short_ref.clone(),
        revision: task.revision,
        lifecycle: task.lifecycle,
        control: task.control,
    }
}

pub(super) fn ref_of_request(request: &LedgerRequest) -> RequestRef {
    RequestRef {
        id: request.id,
        short_ref: request.short_ref.clone(),
        revision: request.revision,
        state: request.state,
    }
}

pub(super) fn ref_of_continuation(value: &LedgerContinuation) -> ContinuationRef {
    ContinuationRef {
        id: value.id,
        state: value.state,
        hold: value.hold,
        message_id: value.message_id,
    }
}

/// A `ledger_dependencies` row (ORK-896).
pub(super) fn dependency(row: &SqliteRow) -> Result<LedgerDependency> {
    Ok(LedgerDependency {
        id: id(row, "id")?,
        task_id: LedgerTaskId(id(row, "task_id")?),
        dependency_key: get(row, "dependency_key")?,
        kind: parsed(row, "kind", DependencyKind::parse)?,
        description: get(row, "description")?,
        until_ms: get(row, "until_ms")?,
        timezone: get(row, "timezone")?,
        upstream_task_id: optional_id(row, "upstream_task_id")?.map(LedgerTaskId),
        state: parsed(row, "state", DependencyState::parse)?,
        satisfied_by: optional(row, "satisfied_by", LedgerActor::parse)?,
        satisfied_run_id: optional_id(row, "satisfied_run_id")?,
        satisfied_system_id: optional_id(row, "satisfied_system_id")?.map(LedgerContinuationId),
        satisfied_version: get(row, "satisfied_version")?,
        evidence: get::<Option<String>>(row, "evidence")?
            .as_deref()
            .map(json)
            .transpose()?
            .unwrap_or_default(),
        satisfied_reason: get(row, "satisfied_reason")?,
        satisfied_ms: get(row, "satisfied_ms")?,
        created_ms: get(row, "created_ms")?,
        updated_ms: get(row, "updated_ms")?,
    })
}

/// A `ledger_system_continuations` row (ORK-896).
pub(super) fn system_continuation(row: &SqliteRow) -> Result<LedgerSystemContinuation> {
    let hop: i64 = get(row, "hop")?;
    Ok(LedgerSystemContinuation {
        id: LedgerContinuationId(id(row, "id")?),
        task_id: LedgerTaskId(id(row, "task_id")?),
        cause: parsed(row, "cause", SystemCause::parse)?,
        dependency_id: id(row, "dependency_id")?,
        parent_id: optional_id(row, "parent_id")?.map(LedgerContinuationId),
        hop: u8::try_from(hop).map_err(unavailable)?,
        due_ms: get(row, "due_ms")?,
        state: parsed(row, "state", SystemContinuationState::parse)?,
        deferral: optional(row, "deferral", SystemDeferral::parse)?,
        retry_ms: get(row, "retry_ms")?,
        closed: optional(row, "closed", SystemClosed::parse)?,
        message_id: optional_id(row, "message_id")?,
        admitted_ms: get(row, "admitted_ms")?,
        created_by: parsed(row, "created_by", LedgerActor::parse)?,
        created_run_id: optional_id(row, "created_run_id")?,
        created_ms: get(row, "created_ms")?,
        updated_ms: get(row, "updated_ms")?,
    })
}

pub(super) fn ref_of_system(value: &LedgerSystemContinuation) -> SystemContinuationRef {
    SystemContinuationRef {
        id: value.id,
        state: value.state,
        due_ms: value.due_ms,
        hop: value.hop,
    }
}
