//! Browser-only sessions. Cookie token values never authenticate as machine Bearer tokens.
use super::*;
use axum::{extract::rejection::JsonRejection, http::Method};
use sha2::{Digest, Sha256};

const COOKIE: &str = "orkestr_v2_session";
const SESSION_PATH: &str = "/api/v2/browser/session";
const TTL: u32 = 43200;

fn forbidden(code: &'static str) -> Error {
    Error(StatusCode::FORBIDDEN, code, "Browser request rejected")
}
fn token(headers: &HeaderMap) -> Result<String, Error> {
    let mut found = None;
    for value in headers.get_all(header::COOKIE) {
        for part in value.to_str().map_err(|_| unauthorized())?.split(';') {
            if let Some((name, value)) = part.trim().split_once('=') {
                if name == COOKIE {
                    if found.is_some()
                        || value.len() != 64
                        || !value.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return Err(unauthorized());
                    }
                    found = Some(value.to_owned());
                }
            }
        }
    }
    found.ok_or_else(unauthorized)
}
pub(crate) fn stored(token: &str) -> String {
    format!("browser:{token}")
}
fn csrf(token: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("orkestr-v2-browser-csrf-v1:{token}").as_bytes())
    )
}
fn equal(a: &str, b: &str) -> bool {
    let a = Sha256::digest(a.as_bytes());
    let b = Sha256::digest(b.as_bytes());
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        None
    } else {
        Some(value)
    }
}
fn same_origin(state: &AppState, headers: &HeaderMap) -> Result<(), Error> {
    if single(headers, "origin") != Some(state.origin.as_str()) {
        return Err(forbidden("origin_rejected"));
    }
    if single(headers, "host") != Some(state.authority.as_str()) {
        return Err(forbidden("host_rejected"));
    }
    Ok(())
}
/// Exact stored browser credential for transaction-time authentication.
pub(crate) fn credential(headers: &HeaderMap) -> Result<String, Error> {
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(unauthorized());
    }
    Ok(stored(&token(headers)?))
}
pub(crate) async fn owner(state: &AppState, headers: &HeaderMap) -> Result<OwnerId, Error> {
    if single(headers, "host") != Some(state.authority.as_str()) {
        return Err(forbidden("host_rejected"));
    }
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(unauthorized());
    }
    state
        .store
        .authenticate(&stored(&token(headers)?))
        .await?
        .ok_or_else(unauthorized)
}
/// The exact credential of a password-signed-in owner browser session: a
/// machine token or a service session is refused. The check of the owner's
/// credentials (ORK-826) and sites (ORK-834) pages.
pub(crate) async fn password_session(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<String, Error> {
    owner(state, headers).await?;
    let credential = credential(headers)?;
    state
        .store
        .vault_owner(&credential)
        .await
        .map_err(crate::vault_http::failure)?;
    Ok(credential)
}
pub(crate) async fn guard(
    state: &AppState,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Result<(), Error> {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(());
    }
    if path == SESSION_PATH && *method == Method::POST {
        // Credentials bootstrap browser authority; there is no CSRF token before login.
        same_origin(state, headers)?;
        if headers.contains_key(header::AUTHORIZATION) {
            return Err(unauthorized());
        }
    } else if headers.contains_key(header::COOKIE) {
        same_origin(state, headers)?;
        owner(state, headers).await?;
        let supplied =
            single(headers, "x-orkestr-csrf").ok_or_else(|| forbidden("csrf_rejected"))?;
        if !equal(supplied, &csrf(&token(headers)?)) {
            return Err(forbidden("csrf_rejected"));
        }
    }
    Ok(())
}
/// A browser session token: 32 bytes (256 bits) from the operating system's
/// random source, as 64 lower-case hex characters (the cookie format `token()`
/// accepts). Remembered sessions live long, so the full width matters.
pub(crate) fn session_token() -> String {
    use argon2::password_hash::rand_core::{OsRng, RngCore};
    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
pub(crate) fn cookie(state: &AppState, token: &str, ttl: u32) -> String {
    let secure = if state.origin.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    format!("{COOKIE}={token}; Path=/api/v2; HttpOnly; SameSite=Strict; Max-Age={ttl}{secure}")
}
pub(crate) async fn body(
    state: &AppState,
    owner: &OwnerId,
    token: &str,
) -> Result<Json<orkestr_v2_contracts::BrowserSessionProjection>, Error> {
    Ok(Json(orkestr_v2_contracts::BrowserSessionProjection {
        owner_id: owner.clone(),
        csrf_token: csrf(token),
        global_conversation_id: state.store.global(owner).await?,
    }))
}
/// Browser sign-in body: the owner's credentials and an optional opt-in to
/// stay signed in on this device. The shared `Credentials` contract (setup,
/// machine sign-in) is unchanged.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserLogin {
    pub(crate) username: String,
    pub(crate) password: String,
    #[serde(default)]
    pub(crate) remember: bool,
}
pub async fn login(
    State(state): State<AppState>,
    peer: auth_limits::Peer,
    headers: HeaderMap,
    login: Result<Json<BrowserLogin>, JsonRejection>,
) -> Result<Response, auth_limits::AuthError> {
    let (credentials, remember) = match login {
        Ok(Json(login)) => (
            Ok(Json(Credentials {
                username: login.username,
                password: login.password,
            })),
            login.remember,
        ),
        Err(rejection) => (Err(rejection), false),
    };
    let (owner, verified_hash) = auth::verify_credentials(&state, peer, credentials).await?;
    let value = session_token();
    // Ordinary sign-in keeps its fixed lifetime; a remembered one gets a device.
    let ttl = if remember {
        let policy = crate::browser_devices::policy();
        state
            .store
            .save_verified_device_session(
                &stored(&value),
                &owner,
                &verified_hash,
                &crate::browser_devices::label(&headers),
                policy,
            )
            .await?
            .ok_or_else(unauthorized)?;
        u32::try_from(policy.sliding_secs).unwrap_or(TTL)
    } else {
        if !state
            .store
            .save_verified_session(&stored(&value), &owner, &verified_hash)
            .await?
        {
            return Err(unauthorized().into());
        }
        TTL
    };
    // Rotate an existing cookie only after successful credential verification.
    if let Ok(old) = token(&headers) {
        state.store.revoke_session(&stored(&old)).await?;
    }
    Ok((
        [(header::SET_COOKIE, cookie(&state, &value, ttl))],
        body(&state, &owner, &value).await?,
    )
        .into_response())
}
pub async fn session(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Error> {
    let owner = owner(&state, &headers).await?;
    let value = token(&headers)?;
    let mut response = (
        [(header::CACHE_CONTROL, "no-store")],
        body(&state, &owner, &value).await?,
    )
        .into_response();
    // A remembered sign-in renews here (written at most hourly) and its cookie
    // follows the session's remaining lifetime; ordinary sessions are untouched.
    if let Some(remaining) = state
        .store
        .renew_device_session(&stored(&value), crate::browser_devices::policy())
        .await?
        .and_then(|remaining| u32::try_from(remaining).ok())
        .filter(|remaining| *remaining > 0)
    {
        response.headers_mut().insert(
            header::SET_COOKIE,
            cookie(&state, &value, remaining).parse().unwrap(),
        );
    }
    Ok(response)
}
pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Error> {
    owner(&state, &headers).await?;
    state
        .store
        .revoke_session(&stored(&token(&headers)?))
        .await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, cookie(&state, "", 0))],
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_tokens_are_64_hex_characters_from_32_random_bytes() {
        let tokens: Vec<_> = (0..64).map(|_| session_token()).collect();
        for token in &tokens {
            assert_eq!(token.len(), 64);
            assert!(token
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        }
        let distinct: std::collections::BTreeSet<_> = tokens.iter().collect();
        assert_eq!(distinct.len(), tokens.len());
    }
    #[tokio::test]
    async fn https_cookie_is_secure_and_http_cookie_is_host_only() {
        let home = std::path::PathBuf::from(std::env::var_os("ORKESTR_V2_HOME").unwrap());
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join(format!("cookie-test-{}.sqlite3", Uuid::new_v4()));
        let store = Store::open(&path).await.unwrap();
        for origin in ["https://example.test", "http://127.0.0.1:47110"] {
            let state = AppState::new(
                store.clone(),
                "synthetic-bootstrap-cookie-test-only".into(),
                origin.into(),
            )
            .unwrap();
            let header = cookie(&state, "synthetic", TTL);
            assert!(header.contains("HttpOnly; SameSite=Strict"));
            assert!(!header.contains("Domain="));
            assert_eq!(header.contains("; Secure"), origin.starts_with("https:"));
        }
        store.close().await;
        std::fs::remove_file(path).unwrap();
    }
}
