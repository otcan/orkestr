use super::*;
use crate::auth_limits::{AuthError, Key, Peer};
use axum::extract::Path;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    username: String,
    current_password: String,
    label: String,
    purpose: Option<CredentialPurpose>,
    conversation_scope: Option<Uuid>,
    iteration_plan: Option<orkestr_v2_store_sqlite::ledger::IterationPlan>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum CredentialPurpose {
    Coordinator,
    Alerts,
}

pub async fn create(
    State(state): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(input): Json<Create>,
) -> Result<impl IntoResponse, AuthError> {
    let (scope, alerts) = match (input.purpose, input.conversation_scope) {
        (None, None) => (None, false),
        (Some(CredentialPurpose::Alerts), None) => (None, true),
        (Some(CredentialPurpose::Coordinator), Some(id)) if !id.is_nil() => {
            (Some(ConversationId(id)), false)
        }
        _ => {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "invalid_service_scope",
                "Only coordinator credentials require a conversation scope",
            )
            .into())
        }
    };
    if input.iteration_plan.is_some() && scope.is_none() {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "invalid_service_scope",
            "A setup plan requires a scoped coordinator",
        )
        .into());
    }
    let owner = browser::owner(&state, &headers).await?;
    let (verified, hash) = auth::verify_credentials(
        &state,
        peer,
        Ok(Json(Credentials {
            username: input.username,
            password: input.current_password,
        })),
    )
    .await?;
    if verified != owner {
        return Err(unauthorized().into());
    }
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let browser = browser::credential(&headers)?;
    let issued = if let (Some(id), Some(plan)) = (scope.as_ref(), input.iteration_plan.as_ref()) {
        state
            .store
            .create_iteration_service_credential(&browser, &hash, &input.label, &token, id, plan)
            .await?
    } else if alerts {
        state
            .store
            .create_alerts_service_credential(&browser, &hash, &input.label, &token)
            .await?
    } else {
        state
            .store
            .create_scoped_service_credential(&browser, &hash, &input.label, &token, scope.as_ref())
            .await?
    };
    let id = issued.ok_or_else(unauthorized)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({"id":id,"service_token":token,"expires_in":2592000})),
    ))
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Error> {
    browser::owner(&state, &headers).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(
            state
                .store
                .service_credentials(&browser::credential(&headers)?)
                .await?,
        ),
    ))
}

pub async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, Error> {
    browser::owner(&state, &headers).await?;
    if !state
        .store
        .revoke_service_credential(&browser::credential(&headers)?, &id)
        .await?
    {
        return Err(unauthorized());
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    service_token: String,
}

/// Exchanges a service token for a session. Attempts count against the stored
/// credential the token belongs to, so a consumer retrying a revoked or expired
/// key locks out only that key; tokens no credential has count against their
/// source address.
pub async fn exchange(
    State(state): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(input): Json<Exchange>,
) -> Result<Response, AuthError> {
    machine_request(&headers)?;
    let limits = &state.auth_limits.service;
    // Bound all lookups globally. Loopback can be shared by unrelated local
    // consumers or proxy clients, so it has no separate pre-lookup cap.
    let lookup = match peer {
        Peer::Loopback => limits.begin(&[Key::ServiceServer]),
        _ => limits.begin(&[Key::ServiceSource(peer), Key::ServiceServer]),
    }?;
    drop(lookup);
    let well_formed = input.service_token.len() == 64
        && input.service_token.bytes().all(|b| b.is_ascii_hexdigit());
    let credential = if well_formed {
        state
            .store
            .service_credential_of(&input.service_token)
            .await?
    } else {
        None
    };
    let Some(credential) = credential else {
        let _failure = limits.begin(&[Key::Source(peer), Key::Server])?;
        return Err(unauthorized().into());
    };
    let attempt = limits.begin(&[Key::ServiceCredential(credential)])?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let owner = match state
        .store
        .exchange_service_session(&input.service_token, &browser::stored(&token))
        .await
    {
        // Revoked or expired: the attempt is dropped and counts as a failure.
        Ok(owner) => owner.ok_or_else(unauthorized)?,
        Err(error) => {
            attempt.cleared();
            return Err(error.into());
        }
    };
    attempt.cleared();
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (
                header::SET_COOKIE,
                browser::cookie(&state, &token, 43200).as_str(),
            ),
        ],
        browser::body(&state, &owner, &token).await?,
    )
        .into_response())
}

pub(crate) fn scoped_bearer(headers: &HeaderMap) -> Result<&str, Error> {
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

#[cfg(test)]
#[path = "service_credentials_tests.rs"]
mod tests;
