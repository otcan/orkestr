//! Owner controls are distinct from agent reservation and refresh calls.
use super::*;
use crate::conversation_resources_http::{conversation, failure, invalid};
use axum::extract::{rejection::JsonRejection, Path};
use orkestr_v2_store_sqlite::ResourceError;
use serde_json::Value;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/desktops/{slug}/control", get(read).post(change))
        .route(
            "/api/v2/conversations/{id}/desktops/{slug}/watch-refresh",
            post(refresh),
        )
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    action: String,
    version: String,
}

async fn read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response, Error> {
    control(state, headers, slug, None).await
}

async fn change(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    body: Result<Json<Action>, JsonRejection>,
) -> Result<Response, Error> {
    let Json(input) = body.map_err(|_| invalid())?;
    if !matches!(
        input.action.as_str(),
        "take" | "return" | "stop" | "release"
    ) || input.version.len() != 64
    {
        return Err(invalid());
    }
    control(state, headers, slug, Some(input)).await
}

async fn control(
    state: AppState,
    headers: HeaderMap,
    slug: String,
    action: Option<Action>,
) -> Result<Response, Error> {
    if !desktop_slug_valid(&slug) {
        return Err(invalid());
    }
    let owner = browser::owner(&state, &headers).await?;
    let credential = browser::credential(&headers)?;
    let op = action
        .as_ref()
        .map(|a| (a.action.as_str(), a.version.as_str()));
    if matches!(op, Some(("return" | "release", _))) && !broker_free(&state, &slug).await {
        return Err(failure(ResourceError::Conflict(
            "desktop_lease_unconfirmed",
        )));
    }
    let mut result = state
        .store
        .desktop_watch_control(&credential, &owner, &slug, op)
        .await
        .map_err(failure)?;
    if let Some((action, _)) = op {
        eprintln!(
            "desktop_control desk={slug} action={action} mode={}",
            result["mode"]
        );
    }
    // A Core handoff already prevents the next step. Do not tell the
    // owner to interact until the broker confirms the previous step ended.
    if matches!(result["mode"].as_str(), Some("owner" | "stopped")) {
        let version = result["version"].clone();
        let free = broker_free(&state, &slug).await;
        result = state
            .store
            .desktop_watch_control(&credential, &owner, &slug, None)
            .await
            .map_err(failure)?;
        if result["version"] != version {
            return Err(failure(ResourceError::Conflict("desktop_control_changed")));
        }
        result["safe_to_control"] = Value::Bool(free && result["step_active"] == false);
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Refresh {
    since_ms: i64,
}

async fn refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, slug)): Path<(String, String)>,
    body: Result<Json<Refresh>, JsonRejection>,
) -> Result<Response, Error> {
    let caller = crate::desktop_http::caller(&state, &headers).await?;
    let Json(input) = body.map_err(|_| invalid())?;
    let result = state
        .store
        .refresh_watched_task(caller.store(), &conversation(&id)?, &slug, input.since_ms)
        .await
        .map_err(failure)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

async fn broker_free(state: &AppState, slug: &str) -> bool {
    match state.desktop_broker.as_deref() {
        Some(broker) => {
            crate::desktop_owner_actions_http::read_lease(broker, slug)
                .await
                .state
                == "unreserved"
        }
        None => false,
    }
}
