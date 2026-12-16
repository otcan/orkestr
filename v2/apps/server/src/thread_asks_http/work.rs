//! Scoped thread inspection and explicit handoff acknowledgment.
use super::*;
#[cfg(test)]
mod tests;

pub(super) fn router(base: &str) -> Router<AppState> {
    Router::new()
        .route(&format!("{base}/thread-asks/directory"), get(directory))
        .route(
            &format!("{base}/thread-asks/targets/{{target}}/work"),
            get(brief),
        )
        .route(
            &format!("{base}/thread-asks/{{ask}}/handoff"),
            get(read).post(respond),
        )
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<ConversationId>,
    limit: Option<u16>,
}

async fn directory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Result<Query<Page>, QueryRejection>,
) -> Result<Response, Error> {
    let grant = grant(&headers)?;
    let Query(page) = query.map_err(|_| invalid())?;
    let value = state
        .store
        .thread_work_directory(
            &grant,
            &conversation(&id)?,
            page.after.as_ref(),
            page.limit.unwrap_or(20),
        )
        .await
        .map_err(failure)?;
    Ok(Json(value).into_response())
}

async fn brief(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, target)): Path<(String, String)>,
) -> Result<Response, Error> {
    let grant = grant(&headers)?;
    let value = state
        .store
        .thread_work_brief(&grant, &conversation(&id)?, &conversation(&target)?)
        .await
        .map_err(failure)?;
    Ok(Json(value).into_response())
}

async fn read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, ask)): Path<(String, String)>,
) -> Result<Response, Error> {
    let grant = grant(&headers)?;
    let value = state
        .store
        .thread_handoff(&grant, &conversation(&id)?, ask_id(&ask)?)
        .await
        .map_err(failure)?;
    Ok(Json(value).into_response())
}

async fn respond(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, ask)): Path<(String, String)>,
    request: Result<Json<ThreadHandoffRespond>, JsonRejection>,
) -> Result<Response, Error> {
    let grant = grant(&headers)?;
    let value = state
        .store
        .respond_thread_handoff(&grant, &conversation(&id)?, ask_id(&ask)?, &body(request)?)
        .await
        .map_err(failure)?;
    Ok(Json(value).into_response())
}
