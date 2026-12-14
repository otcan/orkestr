//! Task Ledger HTTP surface (docs/v2/task-ledger-architecture.md, ORK-887,
//! ORK-889). Every route calls the same store command handler; tools never
//! write tables directly.
//!
//! Owner (browser cookie with CSRF, or an owner bearer):
//! - `GET /api/v2/ledger`: Needs you, task counts and the snapshot sequence.
//! - `GET /api/v2/ledger/needs-you`: oldest unresolved requests and exact counts.
//! - `GET /api/v2/ledger/tasks?conversation=&closed=&limit=`: tasks.
//! - `GET /api/v2/ledger/tasks/{id}`: one task with requests, responses,
//!   continuations, runs and recent events.
//! - `GET /api/v2/ledger/events?after=&limit=`: events after a sequence.
//! - `POST /api/v2/ledger/commands`: `request.respond`, `request.cancel`, `request.link_task`,
//!   `task.control`, `task.complete`, and `goal.set` (browser session only).
//!   201 with the receipt, 200 for a replay.
//! - `GET|PUT /api/v2/conversations/{id}/ledger/enrollment`: pilot enrollment.
//! - `GET|PUT /api/v2/conversations/{id}/ledger/system-limits`: the system
//!   continuation limits (defaults or the owner's override; `PUT` only with
//!   the owner's browser session).
//!
//! Agent (header `x-orkestr-agent-timer-grant`, the conversation's agent
//! grant; machine requests only, never with a cookie, bearer or Origin; only
//! while the conversation has a dispatched Deep run):
//! - `GET /api/v2/conversations/{id}/ledger/snapshot`
//! - `POST /api/v2/conversations/{id}/ledger/commands`: `task.create`,
//!   `task.checkpoint`, `task.complete`, `task.control`, `request.open`,
//!   `request.cancel`, `request.bind_message`. An agent can never answer a
//!   request for the owner.
//!
//! The actor comes from authentication only; the command body never names it.
use super::*;
use crate::agent_timers_http::grant;
use crate::archived_history_http::owner_credential;
use axum::extract::{
    rejection::{JsonRejection, QueryRejection},
    Path, Query,
};
use orkestr_v2_contracts::ledger::{
    ContinuationState, LedgerCommandEnvelope, LedgerReceipt, LedgerSystemLimits, LedgerTaskId,
    LEDGER_PAGE_MAX,
};
use orkestr_v2_store_sqlite::{ledger::LedgerTaskFilter, ResourceError};

#[path = "ledger_coordinator_http.rs"]
mod coordinator;
#[path = "operator_alerts_http.rs"]
mod operator_alerts;
#[path = "ledger_request_http.rs"]
mod request_context;
#[path = "ledger_task_http.rs"]
mod task_registration;

/// Ledger bodies are small JSON documents.
const BODY_MAX: usize = 64 * 1024;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/ledger", get(overview))
        .route("/api/v2/ledger/needs-you", get(needs_you))
        .route("/api/v2/ledger/tasks", get(tasks))
        .route("/api/v2/ledger/tasks/{task}", get(task_detail))
        .route("/api/v2/ledger/events", get(events))
        .route("/api/v2/ledger/commands", post(owner_command))
        .route(
            "/api/v2/conversations/{id}/ledger/enrollment",
            get(enrollment).put(enroll),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/system-limits",
            get(system_limits).put(set_system_limits),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/snapshot",
            get(agent_snapshot),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/commands",
            post(agent_command),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/whatsapp-status",
            get(whatsapp_status),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/whatsapp-footer",
            post(whatsapp_footer).layer(DefaultBodyLimit::max(512 * 1024)),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/whatsapp-activity",
            get(whatsapp_activity),
        )
        .merge(coordinator::router())
        .merge(task_registration::router())
        .merge(request_context::router())
        .layer(DefaultBodyLimit::max(BODY_MAX))
        .merge(operator_alerts::router())
}

pub(crate) fn invalid() -> Error {
    Error(
        StatusCode::BAD_REQUEST,
        "ledger_invalid",
        "Invalid task ledger request",
    )
}

pub(crate) fn failure(error: ResourceError) -> Error {
    match error {
        ResourceError::Invalid => invalid(),
        ResourceError::Unauthorized => unauthorized(),
        ResourceError::NotFound => Error(StatusCode::NOT_FOUND, "ledger_not_found", "Not found"),
        ResourceError::Conflict(code) => Error(
            StatusCode::CONFLICT,
            code,
            "The task ledger refused this change in its current state",
        ),
        ResourceError::Unavailable => Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "ledger_unavailable",
            "Task ledger unavailable",
        ),
    }
}

pub(crate) fn body<T>(value: Result<Json<T>, JsonRejection>) -> Result<T, Error> {
    value.map(|Json(v)| v).map_err(|_| invalid())
}

/// A canonical, non-nil conversation id; anything else is `ledger_invalid`.
fn conversation(value: &str) -> Result<ConversationId, Error> {
    Uuid::parse_str(value)
        .ok()
        .filter(|id| !id.is_nil() && id.hyphenated().to_string() == value)
        .map(ConversationId)
        .ok_or_else(invalid)
}

fn task_id(value: &str) -> Result<LedgerTaskId, Error> {
    Uuid::parse_str(value)
        .ok()
        .filter(|id| !id.is_nil() && id.hyphenated().to_string() == value)
        .map(LedgerTaskId)
        .ok_or_else(invalid)
}

fn receipt_response(receipt: LedgerReceipt) -> Response {
    let status = if receipt.duplicate {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    (status, Json(receipt)).into_response()
}

async fn overview(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let value = state
        .store
        .ledger_overview(&credential, &owner)
        .await
        .map_err(failure)?;
    Ok(Json(value).into_response())
}

async fn needs_you(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let snapshot = state
        .store
        .ledger_needs_you(&credential, &owner)
        .await
        .map_err(failure)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(snapshot)).into_response())
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskListing {
    conversation: Option<String>,
    closed: Option<bool>,
    limit: Option<u32>,
}

async fn tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<TaskListing>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let Query(query) = query.map_err(|_| invalid())?;
    let limit = query.limit.unwrap_or(100);
    if limit == 0 || limit > LEDGER_PAGE_MAX {
        return Err(invalid());
    }
    let filter = LedgerTaskFilter {
        conversation: query
            .conversation
            .as_deref()
            .map(conversation)
            .transpose()?,
        include_closed: query.closed.unwrap_or(false),
        limit,
    };
    let tasks = state
        .store
        .ledger_tasks(&credential, &owner, &filter)
        .await
        .map_err(failure)?;
    Ok(Json(serde_json::json!({ "tasks": tasks })).into_response())
}

async fn task_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task): Path<String>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let detail = state
        .store
        .ledger_task_detail(&credential, &owner, &task_id(&task)?)
        .await
        .map_err(failure)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(detail)).into_response())
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventListing {
    after: Option<i64>,
    limit: Option<u32>,
}

async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<EventListing>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let Query(query) = query.map_err(|_| invalid())?;
    let after = query.after.unwrap_or(0);
    let limit = query.limit.unwrap_or(100);
    if after < 0 || limit == 0 || limit > LEDGER_PAGE_MAX {
        return Err(invalid());
    }
    let events = state
        .store
        .ledger_events_after(&credential, &owner, after, limit)
        .await
        .map_err(failure)?;
    Ok(Json(serde_json::json!({ "events": events })).into_response())
}

async fn owner_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    envelope: Result<Json<LedgerCommandEnvelope>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let envelope = body(envelope)?;
    if !envelope.is_valid() {
        return Err(invalid());
    }
    let receipt = state
        .store
        .ledger_owner_command(&credential, &owner, &envelope)
        .await
        .map_err(failure)?;
    // A web answer committed an owner input and a Core-owned window intent
    // together with the ledger response: wake the existing dispatcher, which
    // stays the only launcher and re-checks everything at admission. Also on a
    // replay: the first caller may have disconnected before its wake, and a
    // wake is idempotent.
    if receipt
        .continuation
        .as_ref()
        .is_some_and(|c| c.state == ContinuationState::Queued)
    {
        if let Some(controller) = &state.window_controller {
            controller.wake_source_continuation(&credential);
        }
    }
    Ok(receipt_response(receipt))
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Enrollment {
    enrolled: bool,
}

/// `PUT` answer: the resulting state and whether this call changed it.
#[derive(serde::Serialize)]
struct EnrollmentChange {
    enrolled: bool,
    changed: bool,
}

async fn enrollment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let enrolled = state
        .store
        .ledger_enrollment(&credential, &owner, &conversation(&id)?)
        .await
        .map_err(failure)?;
    Ok(Json(Enrollment { enrolled }).into_response())
}

async fn enroll(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Result<Json<Enrollment>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let request = body(request)?;
    let changed = state
        .store
        .ledger_enroll(&credential, &owner, &conversation(&id)?, request.enrolled)
        .await
        .map_err(failure)?;
    Ok(Json(EnrollmentChange {
        enrolled: request.enrolled,
        changed,
    })
    .into_response())
}

/// `PUT …/ledger/system-limits` body: the owner's override, or `null` to
/// return to the defaults (ORK-896, owner decision of 8 December 2026).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitsChange {
    limits: Option<LedgerSystemLimits>,
}

async fn system_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let view = state
        .store
        .ledger_system_limits(&credential, &owner, &conversation(&id)?)
        .await
        .map_err(failure)?;
    Ok(Json(view).into_response())
}

/// Only the owner's own browser session changes them (the store refuses a
/// bearer or the adapter's machine session).
async fn set_system_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Result<Json<LimitsChange>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let request = body(request)?;
    let view = state
        .store
        .set_ledger_system_limits(
            &credential,
            &owner,
            &conversation(&id)?,
            request.limits.as_ref(),
        )
        .await
        .map_err(failure)?;
    Ok(Json(view).into_response())
}

async fn agent_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Error> {
    let grant = grant(&headers)?;
    let snapshot = state
        .store
        .ledger_agent_snapshot(&grant, &conversation(&id)?)
        .await
        .map_err(failure)?;
    Ok(Json(snapshot).into_response())
}

async fn agent_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    envelope: Result<Json<LedgerCommandEnvelope>, JsonRejection>,
) -> Result<Response, Error> {
    let grant = grant(&headers)?;
    let conversation = conversation(&id)?;
    let envelope = body(envelope)?;
    if !envelope.is_valid() {
        return Err(invalid());
    }
    let receipt = state
        .store
        .ledger_agent_command(&grant, &conversation, &envelope)
        .await
        .map_err(failure)?;
    Ok(receipt_response(receipt))
}

#[cfg(test)]
#[path = "ledger_http_tests.rs"]
mod tests;

/// Scoped status rendering for the authenticated adapter.
async fn whatsapp_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let text = state
        .store
        .ledger_whatsapp_status(
            &credential,
            &owner,
            &crate::conversation_resources_http::conversation(&id)?,
        )
        .await
        .map_err(|error| match error {
            ResourceError::Unauthorized => Error(
                StatusCode::FORBIDDEN,
                "adapter_required",
                "Adapter session required",
            ),
            other => failure(other),
        })?;
    Ok(Json(serde_json::json!({"text":text})).into_response())
}

/// Read-only footer rendering for the authenticated adapter.
async fn whatsapp_footer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Result<Json<RenderReplyRequest>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let Json(request) = request.map_err(|_| invalid())?;
    if request.text.len() > SETTINGS_RENDER_MAX {
        return Err(invalid());
    }
    let footer = state
        .store
        .ledger_whatsapp_footer(
            &credential,
            &owner,
            &crate::conversation_resources_http::conversation(&id)?,
            &request.text,
        )
        .await
        .map_err(|error| {
            if matches!(error, ResourceError::Unauthorized) {
                Error(
                    StatusCode::FORBIDDEN,
                    "adapter_required",
                    "Adapter session required",
                )
            } else {
                failure(error)
            }
        })?;
    Ok(Json(serde_json::json!({"footer": footer})).into_response())
}

/// Scoped state only. The transport, never this read, owns notifications.
async fn whatsapp_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let conversation = crate::conversation_resources_http::conversation(&id)?;
    let rows = state
        .store
        .ledger_whatsapp_activity(&credential, &owner, &conversation)
        .await
        .map_err(|error| match error {
            ResourceError::Unauthorized => Error(
                StatusCode::FORBIDDEN,
                "adapter_required",
                "Adapter session required",
            ),
            other => failure(other),
        })?;
    Ok(Json(serde_json::json!({"conversation_id":conversation,"rows":rows})).into_response())
}
