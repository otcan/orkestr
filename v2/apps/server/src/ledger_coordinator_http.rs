use super::*;
use orkestr_v2_contracts::ledger::CoordinatorCommandEnvelope;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v2/conversations/{id}/ledger/coordinator-commands",
            post(command),
        )
        .route(
            "/api/v2/conversations/{id}/ledger/coordinator-answers",
            get(answers),
        )
}

fn credential(headers: &HeaderMap) -> Result<&str, Error> {
    machine_request(headers)?;
    if headers.contains_key(header::COOKIE) || headers.contains_key(AGENT_TIMER_GRANT_HEADER) {
        return Err(unauthorized());
    }
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let token = values
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(unauthorized)?;
    if values.next().is_some() {
        return Err(unauthorized());
    }
    Ok(token)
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
        .ledger_coordinator_command(credential(&headers)?, &conversation(&id)?, body(envelope)?)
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
    let secret = credential(&headers)?;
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
