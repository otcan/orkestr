//! Task Center owner-browser reads. Task Ledger keeps its existing authority.
use super::*;
use axum::extract::{rejection::QueryRejection, Query};
use orkestr_v2_contracts::task_center::{TaskListQuery, ThreadListQuery};
use orkestr_v2_store_sqlite::ResourceError;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/task-center/counters", get(counters))
        .route("/api/v2/task-center/tasks", get(tasks))
        .route("/api/v2/task-center/threads", get(threads))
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
        .task_center_counters(&credential, &owner)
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
        .task_center_tasks(&credential, &owner, &query)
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
        .task_center_threads(&credential, &owner, &query)
        .await
        .map(output)
        .map_err(failure)
}
