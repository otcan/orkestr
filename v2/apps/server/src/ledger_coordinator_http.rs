use super::*;
use crate::service_credentials::scoped_bearer;
use orkestr_v2_contracts::ledger::CoordinatorCommandEnvelope;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v2/conversations/{id}/ledger/iteration-setup",
            post(iteration_setup),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/coordinator-commands",
            post(command),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/coordinator-answers",
            get(answers),
        )
}

fn coordinator_failure(error: ResourceError) -> Error {
    match error {
        ResourceError::Conflict("ledger_coordinator_kind_unsupported") => Error(
            StatusCode::BAD_REQUEST,
            "ledger_coordinator_kind_unsupported",
            "The coordinator may open choice and information requests only",
        ),
        ResourceError::Conflict("ledger_coordinator_key_required") => Error(
            StatusCode::BAD_REQUEST,
            "ledger_coordinator_key_required",
            "Coordinator request keys must start with coord:",
        ),
        ResourceError::Conflict("ledger_coordinator_rate_limit") => Error(
            StatusCode::TOO_MANY_REQUESTS,
            "ledger_coordinator_rate_limit",
            "The conversation has reached 20 coordinator open commands in the last hour",
        ),
        _ => failure(error),
    }
}

async fn command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    envelope: Result<Json<CoordinatorCommandEnvelope>, JsonRejection>,
) -> Result<Response, Error> {
    let receipt = state
        .store
        .ledger_coordinator_command(
            scoped_bearer(&headers)?,
            &conversation(&id)?,
            body(envelope)?,
        )
        .await
        .map_err(coordinator_failure)?;
    Ok(receipt_response(receipt))
}

async fn answers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Result<Query<EventListing>, QueryRejection>,
) -> Result<Response, Error> {
    let secret = scoped_bearer(&headers)?;
    let Query(query) = query.map_err(|_| invalid())?;
    let events = state
        .store
        .ledger_coordinator_answers(
            secret,
            &conversation(&id)?,
            query.after.unwrap_or(0),
            query.limit.unwrap_or(100),
        )
        .await
        .map_err(coordinator_failure)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "events": events })),
    )
        .into_response())
}

async fn iteration_setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Result<Json<orkestr_v2_store_sqlite::ledger::IterationSetup>, JsonRejection>,
) -> Result<Response, Error> {
    let view = state
        .store
        .coordinator_iteration_setup(
            scoped_bearer(&headers)?,
            &conversation(&id)?,
            body(request)?,
        )
        .await
        .map_err(coordinator_failure)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(view)).into_response())
}
