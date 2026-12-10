use super::*;
use crate::service_credentials::scoped_bearer;
use orkestr_v2_contracts::operator_alerts::{AlertEvent, PATH};
use orkestr_v2_store_sqlite::operator_alerts::WriteError;

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Input {
    Batch(Vec<AlertEvent>),
    Single(Box<AlertEvent>),
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(PATH, get(list).post(write))
        .layer(DefaultBodyLimit::max(256 * 1024))
}

fn failure(error: WriteError) -> Error {
    match error {
        WriteError::Unauthorized => unauthorized(),
        WriteError::RateLimited => Error(
            StatusCode::TOO_MANY_REQUESTS,
            "operator_alert_rate_limit",
            "The owner reached 1200 alert events in the last hour",
        ),
        WriteError::Store(error) => error.into(),
    }
}

async fn write(
    State(state): State<AppState>,
    headers: HeaderMap,
    input: Result<Json<Input>, JsonRejection>,
) -> Result<Response, Error> {
    let token = scoped_bearer(&headers)?;
    let Json(input) = input.map_err(|error| {
        Error(
            error.status(),
            "operator_alert_invalid",
            "Invalid operator alert input",
        )
    })?;
    let events = match input {
        Input::Single(event) => vec![*event],
        Input::Batch(events) => events,
    };
    let accepted = state
        .store
        .write_operator_alerts(token, &events)
        .await
        .map_err(failure)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({"accepted": accepted, "duplicates": events.len() - accepted})),
    )
        .into_response())
}

async fn list(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Error> {
    if headers.contains_key(AGENT_TIMER_GRANT_HEADER) {
        return Err(unauthorized());
    }
    browser::owner(&state, &headers).await?;
    let snapshot = state
        .store
        .operator_alerts(&browser::credential(&headers)?)
        .await
        .map_err(failure)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(snapshot)).into_response())
}

#[cfg(test)]
#[path = "operator_alerts_http_tests.rs"]
mod tests;
