//! Read the original question in its conversation, including an old source
//! outside the normal transcript page. This route never writes or dispatches.
use super::*;
use orkestr_v2_contracts::ledger::LedgerRequestId;

pub(super) fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v2/conversations/{id}/ledger/requests/{request}",
        get(context),
    )
}

async fn context(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, request)): Path<(String, String)>,
) -> Result<Response, Error> {
    let (owner, credential) = owner_credential(&state, &headers).await?;
    let request = Uuid::parse_str(&request)
        .ok()
        .filter(|id| !id.is_nil())
        .map(LedgerRequestId)
        .ok_or_else(invalid)?;
    let context = state
        .store
        .ledger_request_context(&credential, &owner, &conversation(&id)?, request)
        .await
        .map_err(failure)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(context)).into_response())
}
