//! Interactive owner controls for a Task Center enrollment rollout.
use super::*;
use crate::task_center_http::{output, session};
use axum::extract::{
    rejection::{JsonRejection, QueryRejection},
    Query,
};
use orkestr_v2_contracts::task_center::*;
use orkestr_v2_store_sqlite::ledger::enrollment::{EnrollmentClassification, EnrollmentRules};
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

const MANIFEST: &str = "ORKESTR_V2_TASK_CENTER_ENROLLMENT_MANIFEST";
const RESERVED_POOL: &str = "ORKESTR_V2_TASK_CENTER_RESERVED_POOL";
const APPLY_ENABLED: &str = "ORKESTR_V2_TASK_CENTER_ENROLLMENT_APPLY";

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v2/task-center/enrollment-policy",
            get(policy).put(set_policy),
        )
        .route("/api/v2/task-center/enrollment-plan", post(plan))
        .route("/api/v2/task-center/enrollment-apply", post(apply))
        .route("/api/v2/task-center/enrollment-undo", post(undo))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

#[derive(Deserialize)]
struct ReservedPool {
    conversations: BTreeSet<Uuid>,
}

fn read_json<T: DeserializeOwned>(var: &str) -> Option<T> {
    let path = std::env::var_os(var)?;
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut buffer = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut buffer).ok()?;
    if buffer.len() > 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&buffer).ok()
}

async fn rules() -> EnrollmentRules {
    tokio::task::spawn_blocking(|| EnrollmentRules {
        reserved: read_json::<ReservedPool>(RESERVED_POOL)
            .map(|pool| pool.conversations)
            .filter(|pool| pool.len() >= 4 && !pool.contains(&Uuid::nil())),
        classifications: read_json::<BTreeMap<Uuid, EnrollmentClassification>>(MANIFEST)
            .unwrap_or_default(),
    })
    .await
    .unwrap_or_default()
}

fn query(
    value: Result<Query<EnrollmentPolicyQuery>, QueryRejection>,
) -> Result<ConversationId, Error> {
    let Query(query) = value.map_err(|_| ledger_http::invalid())?;
    if query.conversation.0.is_nil() {
        return Err(ledger_http::invalid());
    }
    Ok(query.conversation)
}

async fn policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    conversation: Result<Query<EnrollmentPolicyQuery>, QueryRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    state
        .store
        .task_center_enrollment_policy(&credential, &owner, &query(conversation)?)
        .await
        .map(output)
        .map_err(ledger_http::failure)
}

async fn set_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    conversation: Result<Query<EnrollmentPolicyQuery>, QueryRejection>,
    body: Result<Json<EnrollmentPolicyUpdate>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let request = ledger_http::body(body)?;
    if request.conversation != query(conversation)? {
        return Err(ledger_http::invalid());
    }
    state
        .store
        .update_task_center_enrollment_policy(&credential, &owner, &request)
        .await
        .map(output)
        .map_err(ledger_http::failure)
}

async fn plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<EnrollmentPlanRequest>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let request = ledger_http::body(body)?;
    state
        .store
        .task_center_enrollment_plan(&credential, &owner, &request, &rules().await)
        .await
        .map(output)
        .map_err(ledger_http::failure)
}

async fn apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<EnrollmentApplyRequest>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let request = ledger_http::body(body)?;
    let enabled = std::env::var_os(APPLY_ENABLED).is_some_and(|value| value == "1");
    let rules = if enabled {
        rules().await
    } else {
        EnrollmentRules::default()
    };
    state
        .store
        .apply_task_center_enrollment(&credential, &owner, &request, &rules, enabled)
        .await
        .map(output)
        .map_err(ledger_http::failure)
}

async fn undo(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<EnrollmentUndoRequest>, JsonRejection>,
) -> Result<Response, Error> {
    let (owner, credential) = session(&state, &headers).await?;
    let request = ledger_http::body(body)?;
    state
        .store
        .undo_task_center_enrollment(&credential, &owner, request.batch_id)
        .await
        .map(output)
        .map_err(ledger_http::failure)
}
