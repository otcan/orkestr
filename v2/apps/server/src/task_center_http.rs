//! Task Center owner-browser reads. Task Ledger keeps its existing authority.
use super::*;
use axum::extract::{
    rejection::{JsonRejection, PathRejection, QueryRejection},
    Path, Query,
};
use orkestr_v2_contracts::{
    ledger::{GoalSetTarget, LedgerCommandEnvelope, LedgerGoalId, LedgerTaskId, WorkSubject},
    task_center::{GoalListQuery, GoalWrite, SignalListQuery, TaskListQuery, ThreadListQuery},
};
use orkestr_v2_store_sqlite::ResourceError;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/task-center/counters", get(counters))
        .route("/api/v2/task-center/tasks", get(tasks))
        .route("/api/v2/task-center/signals", get(signals))
        .route("/api/v2/task-center/threads", get(threads))
        .route(
            "/api/v2/task-center/goals",
            get(goals).put(set_goals).post(create_goal),
        )
        .route(
            "/api/v2/task-center/goals/{goal}/history",
            get(goal_history),
        )
        .route(
            "/api/v2/task-center/goals/{goal}",
            axum::routing::put(edit_goal),
        )
        .route("/api/v2/task-center/goals/all", get(all_goals))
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
            "The conversation must be enrolled before changing goals",
        ),
        ResourceError::Conflict("ledger_goal_limit") => Error(
            StatusCode::CONFLICT,
            "ledger_goal_limit",
            "This thread has reached the 32-goal limit.",
        ),
        ResourceError::Conflict("ledger_revision_conflict") => Error(
            StatusCode::CONFLICT,
            "ledger_revision_conflict",
            "This goal changed while you were editing. Reload it to review its latest values.",
        ),
        ResourceError::Conflict("ledger_command_conflict") => Error(
            StatusCode::CONFLICT,
            "ledger_command_conflict",
            "This command ID was already used for a different goal edit.",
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

async fn all_goals(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<GoalListQuery>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    state
        .store
        .task_center_goals_all(&credential, &owner, &query)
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

async fn create_goal(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<GoalConversation>, QueryRejection>,
    body: Result<Json<GoalWrite>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    let Json(body) = body.map_err(|_| failure(ResourceError::Invalid))?;
    if body.expected_revision.is_some() {
        return Err(failure(ResourceError::Invalid));
    }
    let envelope = body.into_command(GoalSetTarget::Create {
        conversation_id: query.conversation,
    });
    write_goal(&state, &owner, &credential, envelope, StatusCode::CREATED).await
}

async fn edit_goal(
    State(state): State<AppState>,
    headers: HeaderMap,
    goal_id: Result<Path<LedgerGoalId>, PathRejection>,
    body: Result<Json<GoalWrite>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Json(body) = body.map_err(|_| failure(ResourceError::Invalid))?;
    let Path(goal_id) = goal_id.map_err(|_| failure(ResourceError::Invalid))?;
    let expected_revision = body
        .expected_revision
        .ok_or_else(|| failure(ResourceError::Invalid))?;
    let envelope = body.into_command(GoalSetTarget::Edit {
        goal_id,
        expected_revision,
    });
    write_goal(&state, &owner, &credential, envelope, StatusCode::OK).await
}

async fn write_goal(
    state: &AppState,
    owner: &OwnerId,
    credential: &str,
    envelope: LedgerCommandEnvelope,
    success: StatusCode,
) -> Result<Response, Error> {
    let receipt = state
        .store
        .ledger_owner_command(credential, owner, &envelope)
        .await
        .map_err(failure)?;
    let status = if receipt.duplicate {
        StatusCode::OK
    } else {
        success
    };
    Ok((status, output(receipt)).into_response())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalHistoryQuery {
    before: Option<i64>,
}

async fn goal_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    goal: Result<Path<LedgerGoalId>, PathRejection>,
    query: Result<Query<GoalHistoryQuery>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| failure(ResourceError::Invalid))?;
    let Path(goal) = goal.map_err(|_| failure(ResourceError::Invalid))?;
    state
        .store
        .task_center_goal_history(&credential, &owner, goal, query.before)
        .await
        .map(output)
        .map_err(failure)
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
