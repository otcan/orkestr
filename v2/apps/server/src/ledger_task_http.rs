//! Task Center conversation reads and WhatsApp adapter status commands.
use super::*;
use orkestr_v2_contracts::{
    ledger::{WhatsappTaskCommand, WhatsappTaskSource},
    task_center::{TaskListQuery, TasksForMessagesQuery},
};
use serde::de::DeserializeOwned;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v2/ledger/conversations/{id}/tasks",
            get(conversation_tasks),
        )
        .route(
            "/api/v2/ledger/conversations/{id}/tasks-for-messages",
            post(tasks_for_messages),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/whatsapp/tasks",
            get(whatsapp_tasks),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/whatsapp/tasks/commands",
            post(whatsapp_command),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/whatsapp/tasks/sources",
            post(whatsapp_source),
        )
}

async fn whatsapp_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Result<Json<WhatsappTaskSource>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let (message_id, duplicate) = state
        .store
        .ledger_whatsapp_task_source(&credential, &owner, &conversation(&id)?, &json(request)?)
        .await
        .map_err(adapter_failure)?;
    let status = if duplicate {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(serde_json::json!({"message_id": message_id}))).into_response())
}

fn json<T: DeserializeOwned>(request: Result<Json<T>, JsonRejection>) -> Result<T, Error> {
    request.map(|Json(value)| value).map_err(|_| invalid())
}

async fn conversation_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Result<Query<TaskListQuery>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = crate::task_center_http::session(&state, &headers).await?;
    let Query(query) = query.map_err(|_| invalid())?;
    state
        .store
        .task_center_conversation_tasks_with_cuts(
            &credential,
            &owner,
            &conversation(&id)?,
            &query,
            &state.cut_releases.accepted_cuts(),
        )
        .await
        .map(crate::task_center_http::output)
        .map_err(failure)
}

async fn tasks_for_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Result<Json<TasksForMessagesQuery>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = crate::task_center_http::session(&state, &headers).await?;
    state
        .store
        .task_center_tasks_for_messages(&credential, &owner, &conversation(&id)?, &json(request)?)
        .await
        .map(crate::task_center_http::output)
        .map_err(failure)
}

fn adapter_failure(error: ResourceError) -> Error {
    if matches!(error, ResourceError::Unauthorized) {
        Error(
            StatusCode::FORBIDDEN,
            "adapter_required",
            "Adapter session required",
        )
    } else {
        failure(error)
    }
}

async fn whatsapp_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    state
        .store
        .ledger_whatsapp_tasks(&credential, &owner, &conversation(&id)?)
        .await
        .map(crate::task_center_http::output)
        .map_err(adapter_failure)
}

async fn whatsapp_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Result<Json<WhatsappTaskCommand>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    state
        .store
        .ledger_whatsapp_task_command(&credential, &owner, &conversation(&id)?, &json(request)?)
        .await
        .map(receipt_response)
        .map_err(adapter_failure)
}
