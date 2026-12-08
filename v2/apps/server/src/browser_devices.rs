//! Remembered browser devices over HTTP (app lane A2): list and revoke the
//! owner's devices. Cookie sessions only; the shared guard enforces the exact
//! Origin, Host and CSRF token on DELETE. Responses never carry a token, a
//! token hash or a network address.
use super::*;
use axum::extract::Path;
use orkestr_v2_store_sqlite::browser_devices::{BrowserDevice, DevicePolicy};

/// Lifetimes of a remembered sign-in (store defaults; policy review pending).
pub(crate) fn policy() -> DevicePolicy {
    DevicePolicy::default()
}

/// A short device label from the browser family and platform only, never the
/// raw User-Agent.
pub(crate) fn label(headers: &HeaderMap) -> String {
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let browser = if agent.contains("Edg/") {
        "Edge"
    } else if agent.contains("Firefox/") || agent.contains("FxiOS/") {
        "Firefox"
    } else if agent.contains("Chrome/") || agent.contains("CriOS/") {
        "Chrome"
    } else if agent.contains("Safari/") {
        "Safari"
    } else {
        "Browser"
    };
    let platform = if agent.contains("iPhone") {
        Some("iPhone")
    } else if agent.contains("iPad") {
        Some("iPad")
    } else if agent.contains("Android") {
        Some("Android")
    } else if agent.contains("Mac OS X") || agent.contains("Macintosh") {
        Some("Mac")
    } else if agent.contains("Windows") {
        Some("Windows")
    } else if agent.contains("Linux") {
        Some("Linux")
    } else {
        None
    };
    match platform {
        Some(platform) => format!("{browser} on {platform}"),
        None => browser.to_owned(),
    }
}

#[derive(serde::Serialize)]
struct DeviceView {
    id: String,
    label: String,
    created_at: i64,
    last_seen_at: i64,
    expires_at: i64,
    current: bool,
}
impl From<BrowserDevice> for DeviceView {
    fn from(device: BrowserDevice) -> Self {
        Self {
            id: device.id,
            label: device.label,
            created_at: device.created_at,
            last_seen_at: device.last_seen_at,
            expires_at: device.expires_at,
            current: device.current,
        }
    }
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Error> {
    let owner = browser::owner(&state, &headers).await?;
    let devices = state
        .store
        .list_devices(&owner, &browser::credential(&headers)?)
        .await?
        .into_iter()
        .map(DeviceView::from)
        .collect::<Vec<_>>();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "devices": devices })),
    ))
}

pub async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Error> {
    let owner = browser::owner(&state, &headers).await?;
    let credential = browser::credential(&headers)?;
    let current = state
        .store
        .list_devices(&owner, &credential)
        .await?
        .into_iter()
        .any(|device| device.current && device.id == id);
    if !state.store.revoke_device(&owner, &id).await? {
        return Err(Error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Device not found",
        ));
    }
    // Revoking this browser's own device signs it out here as well.
    Ok(if current {
        (
            StatusCode::NO_CONTENT,
            [(header::SET_COOKIE, browser::cookie(&state, "", 0))],
        )
            .into_response()
    } else {
        StatusCode::NO_CONTENT.into_response()
    })
}

#[cfg(test)]
#[path = "browser_devices_http_tests.rs"]
pub(crate) mod tests;
