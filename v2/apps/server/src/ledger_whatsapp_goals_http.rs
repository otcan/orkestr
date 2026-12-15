use super::*;
use orkestr_v2_contracts::ledger::whatsapp_goals::{
    WhatsappGoalCommandRequest, WhatsappGoals, WhatsappGoalsFooter,
};

#[derive(serde::Serialize)]
struct GoalsResponse<'a> {
    #[serde(flatten)]
    page: &'a WhatsappGoals,
    summary: &'a WhatsappGoalsFooter,
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v2/conversations/{id}/ledger/whatsapp/goals",
            get(goals),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/whatsapp/goals/commands",
            post(command),
        )
}

async fn goals(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let page = state
        .store
        .ledger_whatsapp_goals(&credential, &owner, &conversation(&id)?)
        .await
        .map_err(adapter_failure)?;
    let response = GoalsResponse {
        page: &page,
        summary: &page.footer,
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response())
}

async fn command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Result<Json<WhatsappGoalCommandRequest>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let envelope = body(request)?.into();
    let receipt = state
        .store
        .ledger_whatsapp_goal_command(&credential, &owner, &conversation(&id)?, &envelope)
        .await
        .map_err(adapter_failure)?;
    let status = if receipt.duplicate {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, [(header::CACHE_CONTROL, "no-store")], Json(receipt)).into_response())
}

pub(super) fn adapter_failure(error: ResourceError) -> Error {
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
