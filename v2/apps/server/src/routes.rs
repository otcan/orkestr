use super::*;
use axum::{
    extract::{
        rejection::{JsonRejection, QueryRejection},
        Path, Query,
    },
    response::sse::{Event, KeepAlive, Sse},
};
use orkestr_v2_application::IntakeStore;
use serde::Deserialize;
use std::convert::Infallible;

#[cfg(test)]
#[path = "web_quote_http_tests.rs"]
mod web_quote_tests;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    after: Option<i64>,
    limit: Option<u32>,
}
/// A conversation snapshot read: forward from `after`, or the newest page
/// below `before` (a chat opens with `before=9223372036854775807`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotPage {
    after: Option<i64>,
    limit: Option<u32>,
    before: Option<i64>,
}
fn invalid_page() -> Error {
    Error(
        StatusCode::BAD_REQUEST,
        "invalid_cursor",
        "Invalid pagination",
    )
}
fn page(q: Result<Query<Page>, QueryRejection>) -> Result<Page, Error> {
    let Query(p) = q.map_err(|_| invalid_page())?;
    checked(p)
}
fn checked(p: Page) -> Result<Page, Error> {
    if p.after.is_some_and(|n| n < 0) || p.limit.is_some_and(|n| n == 0 || n > 100) {
        return Err(invalid_page());
    }
    Ok(p)
}
fn conversation(id: String) -> Result<ConversationId, Error> {
    Uuid::parse_str(&id).map(ConversationId).map_err(|_| {
        Error(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            "Invalid conversation ID",
        )
    })
}
fn json<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Error> {
    body.map(|b| b.0).map_err(|_| {
        Error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid JSON body or body limit exceeded",
        )
    })
}
pub async fn create_project(
    State(s): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<ProjectInput>, JsonRejection>,
) -> Result<impl IntoResponse, Error> {
    let (owner, credential) = crate::archived_history_http::owner_credential(&s, &headers).await?;
    let result = s.store.create_project(&owner, &json(body)?).await?;
    // The project's conversation gets its agent grant at once (ORK-794).
    let _ = crate::conversation_grants::ensure(
        &s,
        &credential,
        &owner,
        &result.project.conversation_id,
    )
    .await;
    Ok((
        if result.duplicate {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(result.project),
    ))
}
pub async fn projects(
    State(s): State<AppState>,
    headers: HeaderMap,
    q: Result<Query<Page>, QueryRejection>,
) -> Result<impl IntoResponse, Error> {
    let owner = owner(&s, &headers).await?;
    let p = page(q)?;
    Ok(Json(
        s.store
            .projects(&owner, p.after.unwrap_or(0), p.limit.unwrap_or(50))
            .await?,
    ))
}
pub async fn snapshot(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    q: Result<Query<SnapshotPage>, QueryRejection>,
) -> Result<impl IntoResponse, Error> {
    let owner = owner(&s, &headers).await?;
    let Query(q) = q.map_err(|_| invalid_page())?;
    let p = checked(Page {
        after: q.after,
        limit: q.limit,
    })?;
    let conversation = conversation(id)?;
    let limit = p.limit.unwrap_or(50);
    let snapshot = match (q.before, p.after) {
        (None, after) => {
            s.store
                .snapshot(&owner, &conversation, after.unwrap_or(0), limit)
                .await?
        }
        // Only the newest page: never the history before it.
        (Some(before), None) if before >= 1 => {
            s.store
                .snapshot_before(&owner, &conversation, before, limit)
                .await?
        }
        _ => return Err(invalid_page()),
    };
    crate::observability::rows(snapshot.messages.len());
    Ok(Json(snapshot))
}
pub async fn message(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<MessageRequest>, JsonRejection>,
) -> Result<impl IntoResponse, Error> {
    let (owner, credential) = crate::archived_history_http::owner_credential(&s, &headers).await?;
    let mut request = json(body)?;
    // Retained UI bundles sent no composer marker. Same-origin browser fetch
    // metadata distinguishes their composer path from password-backed relays.
    if request.owner_input_source.is_none()
        && headers.contains_key(header::COOKIE)
        && headers
            .get("sec-fetch-site")
            .is_some_and(|site| site == "same-origin")
    {
        request.owner_input_source = Some(orkestr_v2_contracts::OwnerInputSource::WebComposer);
    }
    let continuation_source_run_id = request.continuation_source_run_id.clone();
    // The caller states the author it verified: the web composer sends
    // `owner`, a delivery adapter the sender it checked. A session (cookie or
    // bearer) proves only the owner's credential, never who wrote the text:
    // the adapter uses the owner's session for member messages too. Without
    // an explicit author the input is unattributed and never commands a
    // thread ask. Core records the authenticated request source separately;
    // a claimed owner author is never proof of a human browser origin.
    // A re-admitted input names its retired earlier attempt (ORK-780).
    let retry_of = request.retry_of.clone();
    let conversation = conversation(id)?;
    // ORK-792: a continuation of a run a Root-recorded release cut.
    let released = match (&continuation_source_run_id, &s.release_interruptions) {
        (Some(run), Some(records)) => {
            records.grant(&conversation, run, crate::deploy_drain::now_ms())
        }
        _ => None,
    };
    // Own admission and wake across a disconnected HTTP caller. Replays retain
    // their first durable intent; they never gain missing continuation evidence.
    let admitted = tokio::spawn(async move {
        let admitted = s
            .store
            .admit_message_request(
                &credential,
                &owner,
                &conversation,
                request,
                released.as_ref(),
            )
            .await?;
        if let Some(retry_of) = &retry_of {
            // Also on a replay: the link is idempotent, and it only names an
            // attempt Core itself retired for re-admission.
            s.store
                .link_message_retry(
                    &owner,
                    &conversation,
                    &admitted.receipt.message_id,
                    retry_of,
                )
                .await?;
        }
        if continuation_source_run_id.is_some() {
            if let Some(controller) = &s.window_controller {
                controller.wake_source_continuation(&credential);
            }
        }
        // A conversation without its agent grant (created before ORK-794,
        // or its file lost) gets it before its Deep turn needs it. Best
        // effort: a failure is logged and never refuses the input.
        let _ = crate::conversation_grants::ensure(&s, &credential, &owner, &conversation).await;
        Ok::<_, orkestr_v2_application::StoreError>(admitted)
    })
    .await
    .map_err(|_| {
        Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "admission_unavailable",
            "Admission outcome unavailable",
        )
    })??;
    Ok((
        if admitted.duplicate {
            StatusCode::OK
        } else {
            StatusCode::ACCEPTED
        },
        Json(admitted.receipt),
    ))
}
pub async fn events(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    q: Result<Query<Page>, QueryRejection>,
) -> Result<impl IntoResponse, Error> {
    let owner_id = owner(&s, &headers).await?;
    let p = page(q)?;
    let conversation = conversation(id)?;
    let mut after = match headers.get("last-event-id") {
        Some(v) => v
            .to_str()
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or(Error(
                StatusCode::BAD_REQUEST,
                "invalid_cursor",
                "Invalid Last-Event-ID",
            ))?,
        None => p.after.unwrap_or(0),
    };
    let mut batch = s
        .store
        .events(&owner_id, &conversation, after, 100)
        .await
        .map_err(|e| match e {
            StoreError::Invalid => Error(
                StatusCode::CONFLICT,
                "resync_required",
                "Cursor outside retained history; fetch snapshot",
            ),
            e => e.into(),
        })?;
    // Committed changes wake the stream (the browser live channel's feed)
    // instead of a store read every 100 ms; a quiet stream still re-reads
    // and re-checks its session every second.
    let mut changes = s.store.changes().subscribe();
    let stream = async_stream::stream! {
        loop {
            for envelope in batch.drain(..) {
                after=envelope.sequence();
                match Event::default().event(envelope.sse_name()).id(after.to_string()).json_data(&envelope) {
                    Ok(event) => yield Ok::<_,Infallible>(event), Err(_) => return,
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(1), changes.changed()).await;
            changes.borrow_and_update();
            // Lets the commit that woke the stream become visible to readers.
            tokio::time::sleep(Duration::from_millis(50)).await;
            // Recheck authentication during long-lived streams, not just at connection time.
            if owner(&s,&headers).await.is_err() { yield Ok(Event::default().event("session_expired").data("{}")); return; }
            match s.store.events(&owner_id,&conversation,after,100).await {
                Ok(events) => batch=events,
                Err(_) => { yield Ok(Event::default().event("resync_required").data("{}")); return; }
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
