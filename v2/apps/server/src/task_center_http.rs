//! Task Center owner-browser reads. Task Ledger keeps its existing authority.
use super::*;
use axum::extract::{rejection::QueryRejection, Query};
use orkestr_v2_contracts::ledger::{LedgerGoalId, LedgerTaskId, WorkSubject};
use orkestr_v2_contracts::task_center::{SignalListQuery, TaskListQuery, ThreadListQuery};
use orkestr_v2_store_sqlite::ResourceError;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/task-center/counters", get(counters))
        .route("/api/v2/task-center/tasks", get(tasks))
        .route("/api/v2/task-center/signals", get(signals))
        .route("/api/v2/task-center/threads", get(threads))
        .route("/api/v2/task-center/goals", get(goals).put(set_goals))
        .route("/api/v2/task-center/work", get(work))
}

pub(super) async fn session(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(OwnerId, String), Error> {
    let owner = browser::owner(state, headers).await?;
    Ok((owner, browser::credential(headers)?))
}

fn failure(error: ResourceError) -> Error {
    match error {
        ResourceError::Unauthorized => unauthorized(),
        ResourceError::Invalid => Error(
            StatusCode::BAD_REQUEST,
            "task_center_invalid",
            "Invalid Task Center query",
        ),
        ResourceError::NotFound => {
            Error(StatusCode::NOT_FOUND, "task_center_not_found", "Not found")
        }
        ResourceError::Conflict("ledger_not_enrolled") => Error(
            StatusCode::CONFLICT,
            "ledger_not_enrolled",
            "The conversation must be enrolled before enabling goals",
        ),
        ResourceError::Conflict(code) => Error(
            StatusCode::CONFLICT,
            code,
            "Invalid Task Center page cursor. Restart from the first page.",
        ),
        ResourceError::Unavailable => Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "task_center_unavailable",
            "Task Center unavailable",
        ),
    }
}

pub(super) fn output(value: impl serde::Serialize) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

async fn counters(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    state
        .store
        .task_center_counters_with_cuts(&credential, &owner, &state.cut_releases.accepted_cuts())
        .await
        .map(output)
        .map_err(failure)
}

async fn tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<TaskListQuery>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    state
        .store
        .task_center_tasks_with_cuts(
            &credential,
            &owner,
            &query,
            &state.cut_releases.accepted_cuts(),
        )
        .await
        .map(output)
        .map_err(failure)
}

async fn signals(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<SignalListQuery>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    state
        .store
        .task_center_signals(
            &credential,
            &owner,
            &query,
            &state.cut_releases.accepted_cuts(),
        )
        .await
        .map(output)
        .map_err(failure)
}

async fn threads(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<ThreadListQuery>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    state
        .store
        .task_center_threads_with_cuts(
            &credential,
            &owner,
            &query,
            &state.cut_releases.accepted_cuts(),
        )
        .await
        .map(output)
        .map_err(failure)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalConversation {
    conversation: ConversationId,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalSetting {
    goals_enabled: bool,
}

async fn goals(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<GoalConversation>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    state
        .store
        .task_center_goals(&credential, &owner, &query.conversation)
        .await
        .map(output)
        .map_err(failure)
}

async fn set_goals(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<GoalConversation>, QueryRejection>,
    setting: Result<Json<GoalSetting>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    let Json(setting) = setting.map_err(|_| failure(ResourceError::Invalid))?;
    let changed = state
        .store
        .set_task_center_goals(
            &credential,
            &owner,
            &query.conversation,
            setting.goals_enabled,
        )
        .await
        .map_err(failure)?;
    Ok(output(
        serde_json::json!({"goals_enabled": setting.goals_enabled, "changed": changed}),
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkQuery {
    task: Option<LedgerTaskId>,
    goal: Option<LedgerGoalId>,
}

async fn work(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<WorkQuery>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    let subject = match (query.task, query.goal) {
        (Some(id), None) => WorkSubject::Task { id },
        (None, Some(id)) => WorkSubject::Goal { id },
        _ => return Err(failure(ResourceError::Invalid)),
    };
    state
        .store
        .task_center_work(&credential, &owner, subject)
        .await
        .map(output)
        .map_err(failure)
}
