//! Web Push subscriptions over HTTP (app lane A3b). A remembered browser
//! device subscribes to payload-free "needs you" pushes. Cookie sessions only:
//! the shared guard enforces the exact Origin, Host and CSRF token on PUT and
//! DELETE. Responses never carry the endpoint or its keys, and nothing here
//! logs them. Off by default until the sender (A3e) is qualified:
//! `ORKESTR_PUSH=on` opts in; otherwise every route answers `push_disabled`
//! and health does not list `push_v1`. Nothing is sent yet.
use super::*;
use crate::push_vapid::{b64url_decode, Vapid};
use axum::extract::rejection::JsonRejection;
use orkestr_v2_store_sqlite::{push_subscriptions::PushSubscription, Store};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

/// `off` (the default until the sender is qualified) or `on`.
pub const PUSH_ENV: &str = "ORKESTR_PUSH";
/// Operator override of the allowed push service hosts: a comma-separated
/// list of exact host names and `*.<domain>` suffix rules.
pub const PUSH_HOSTS_ENV: &str = "ORKESTR_PUSH_HOSTS";
/// The browsers' own push services (Safari, Chrome, Firefox, Edge).
pub const DEFAULT_HOSTS: &str =
    "*.push.apple.com,fcm.googleapis.com,updates.push.services.mozilla.com,*.notify.windows.com";

#[derive(Debug, PartialEq, Eq)]
enum HostRule {
    Exact(String),
    /// Stored with its leading dot: `.push.apple.com`.
    Suffix(String),
}

/// Push for this installation: where its key lives and which push services
/// it will talk to. The key is created on first use, not at startup.
pub struct Push {
    home: PathBuf,
    hosts: Vec<HostRule>,
    vapid: Mutex<Option<Arc<Vapid>>>,
    /// The VAPID `sub` claim: how a push service can reach the sender.
    contact: String,
}

/// Optional `mailto:` or `https://` contact for push services (the VAPID
/// `sub` claim).
pub const PUSH_CONTACT_ENV: &str = "ORKESTR_PUSH_CONTACT";
/// Used when no contact is configured; a reserved name that reaches no one.
pub const DEFAULT_CONTACT: &str = "mailto:owner@orkestr.invalid";

impl Push {
    /// Trusted startup: `None` when `ORKESTR_PUSH=off`.
    pub fn from_env(home: &Path) -> Result<Option<Self>, &'static str> {
        Self::configure(
            home,
            std::env::var(PUSH_ENV).ok().as_deref(),
            std::env::var(PUSH_HOSTS_ENV).ok().as_deref(),
        )?
        .map(|push| push.with_contact(std::env::var(PUSH_CONTACT_ENV).ok().as_deref()))
        .transpose()
    }

    /// Set the VAPID contact: `mailto:<address>` or `https://<host>[/...]`,
    /// printable ASCII, at most 200 characters.
    pub fn with_contact(mut self, contact: Option<&str>) -> Result<Self, &'static str> {
        if let Some(contact) = contact {
            let shaped =
                (contact.starts_with("mailto:") && contact.len() > 7 && contact.contains('@'))
                    || contact
                        .strip_prefix("https://")
                        .is_some_and(|rest| dns_name(rest.split(['/', ':']).next().unwrap_or("")));
            if contact.len() > 200 || !contact.bytes().all(|b| b.is_ascii_graphic()) || !shaped {
                return Err("ORKESTR_PUSH_CONTACT must be mailto:<address> or https://<host>");
            }
            self.contact = contact.to_owned();
        }
        Ok(self)
    }

    pub(crate) fn contact(&self) -> &str {
        &self.contact
    }

    pub fn configure(
        home: &Path,
        switch: Option<&str>,
        hosts: Option<&str>,
    ) -> Result<Option<Self>, &'static str> {
        let enabled = match switch {
            None | Some("off") => false,
            Some("on") => true,
            Some(_) => return Err("ORKESTR_PUSH must be on or off"),
        };
        // Checked even when off, so a wrong list is found before it matters.
        let hosts = parse_hosts(hosts.unwrap_or(DEFAULT_HOSTS))
            .ok_or("ORKESTR_PUSH_HOSTS must list host names or *.<domain> rules")?;
        if !enabled {
            return Ok(None);
        }
        Ok(Some(Self {
            home: home.to_owned(),
            hosts,
            vapid: Mutex::new(None),
            contact: DEFAULT_CONTACT.to_owned(),
        }))
    }

    fn vapid(&self) -> Result<Arc<Vapid>, Error> {
        self.vapid_key().map_err(|reason| {
            // A fixed reason (never key material) for the operator.
            eprintln!("push: {reason}");
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "push_unavailable",
                "Notifications are not available",
            )
        })
    }

    /// The installation's key, loaded or created once.
    pub(crate) fn vapid_key(&self) -> Result<Arc<Vapid>, &'static str> {
        let mut slot = self
            .vapid
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(vapid) = slot.as_ref() {
            return Ok(vapid.clone());
        }
        let vapid = Vapid::load_or_create(&self.home).map(Arc::new)?;
        *slot = Some(vapid.clone());
        Ok(vapid)
    }

    /// Whether the current host policy allows this push service host.
    pub(crate) fn allows(&self, host: &str) -> bool {
        self.hosts.iter().any(|rule| match rule {
            HostRule::Exact(name) => host == name,
            HostRule::Suffix(suffix) => {
                host.len() > suffix.len() && host.ends_with(suffix.as_str())
            }
        })
    }
}

/// A lower-case DNS name with at least two labels whose top-level label
/// starts with a letter (so never an IP address literal).
fn dns_name(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').count() >= 2
        && name
            .rsplit('.')
            .next()
            .is_some_and(|top| top.starts_with(|c: char| c.is_ascii_lowercase()))
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn parse_hosts(list: &str) -> Option<Vec<HostRule>> {
    let rules = list
        .split(',')
        .map(str::trim)
        .map(|entry| match entry.strip_prefix("*.") {
            Some(domain) if dns_name(domain) => Some(HostRule::Suffix(format!(".{domain}"))),
            None if dns_name(entry) => Some(HostRule::Exact(entry.to_owned())),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!rules.is_empty()).then_some(rules)
}

/// A push endpoint parsed once: validation and delivery use this same value,
/// so what was checked is exactly what is contacted. `Debug` shows only the
/// host: the path is the subscription's bearer capability.
#[derive(PartialEq, Eq)]
pub(crate) struct Endpoint<'a> {
    /// Lower-case DNS name; the port is always 443.
    pub(crate) host: &'a str,
    /// Path and query, starting with `/`.
    pub(crate) path: &'a str,
}

/// `https://<host>[:443]/<path>`: no user name, other port, fragment or IP
/// literal; printable ASCII only.
pub(crate) fn parse_endpoint(endpoint: &str) -> Option<Endpoint<'_>> {
    if !(1..=2048).contains(&endpoint.len()) || !endpoint.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let rest = endpoint.strip_prefix("https://")?;
    let (authority, path) = rest.split_at(rest.find('/')?);
    if path.len() < 2 || path.contains('#') {
        return None;
    }
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    dns_name(host).then_some(Endpoint { host, path })
}

impl std::fmt::Debug for Endpoint<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Endpoint")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

/// Start-up housekeeping for push (only when push is on): remove the
/// subscriptions of revoked or expired devices, and every subscription when
/// the installation has no VAPID key yet. Those were made under a key that
/// no longer exists (a lost or reset home), so every push to them would be
/// refused; the new key is created on first use. Returns how many
/// subscriptions were removed.
pub async fn startup(store: &Store, home: &Path) -> Result<u64, &'static str> {
    let swept = store
        .sweep_push_subscriptions()
        .await
        .map_err(|_| "push subscriptions cannot be swept")?;
    let keyless = match std::fs::symlink_metadata(home.join(crate::push_vapid::KEY_FILE)) {
        Ok(_) => false,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => return Err("push key state cannot be read"),
    };
    let cleared = if keyless {
        store
            .clear_push_subscriptions()
            .await
            .map_err(|_| "push subscriptions cannot be cleared")?
    } else {
        0
    };
    Ok(swept + cleared)
}

fn endpoint_host(endpoint: &str) -> Option<&str> {
    parse_endpoint(endpoint).map(|parsed| parsed.host)
}

/// `PushSubscription.toJSON()` as browsers send it.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionBody {
    endpoint: String,
    keys: SubscriptionKeys,
    /// Always null in current browsers; accepted and not stored.
    #[serde(rename = "expirationTime", default)]
    _expiration_time: Option<serde_json::Number>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscriptionKeys {
    p256dh: String,
    auth: String,
}

fn invalid() -> Error {
    Error(
        StatusCode::BAD_REQUEST,
        "subscription_invalid",
        "Push subscription rejected",
    )
}

fn validate(push: &Push, body: SubscriptionBody) -> Result<PushSubscription, Error> {
    let host = endpoint_host(&body.endpoint).ok_or_else(invalid)?;
    if !push.allows(host) {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "push_host_not_allowed",
            "This push service is not allowed",
        ));
    }
    // An uncompressed P-256 point and a 16-byte authentication secret.
    let p256dh = b64url_decode(body.keys.p256dh.trim_end_matches('=')).ok_or_else(invalid)?;
    let auth = b64url_decode(body.keys.auth.trim_end_matches('=')).ok_or_else(invalid)?;
    if p256dh.len() != 65 || p256dh[0] != 0x04 || auth.len() != 16 {
        return Err(invalid());
    }
    Ok(PushSubscription {
        endpoint: body.endpoint,
        p256dh: body.keys.p256dh,
        auth: body.keys.auth,
    })
}

fn enabled(state: &AppState) -> Result<&Arc<Push>, Error> {
    state.push.as_ref().ok_or(Error(
        StatusCode::NOT_FOUND,
        "push_disabled",
        "Notifications are turned off on this server",
    ))
}

fn no_store<T: IntoResponse>(body: T) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], body).into_response()
}

/// The public key browsers subscribe with (never the private key).
pub async fn vapid_key(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let push = enabled(&state)?;
    browser::owner(&state, &headers).await?;
    let vapid = push.vapid()?;
    Ok(no_store(Json(
        serde_json::json!({ "public_key": vapid.public_key() }),
    )))
}

/// Whether this browser can subscribe (a remembered device) and whether it
/// has. Never the endpoint.
pub async fn status(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Error> {
    enabled(&state)?;
    let owner = browser::owner(&state, &headers).await?;
    let credential = browser::credential(&headers)?;
    let remembered = state
        .store
        .list_devices(&owner, &credential)
        .await?
        .iter()
        .any(|device| device.current);
    let subscribed = state
        .store
        .has_push_subscription(&owner, &credential)
        .await?;
    Ok(no_store(Json(serde_json::json!({
        "remembered": remembered,
        "subscribed": subscribed,
    }))))
}

/// Store or replace this remembered device's subscription.
pub async fn subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<SubscriptionBody>, JsonRejection>,
) -> Result<StatusCode, Error> {
    let push = enabled(&state)?;
    let owner = browser::owner(&state, &headers).await?;
    let credential = browser::credential(&headers)?;
    let Ok(Json(body)) = body else {
        return Err(invalid());
    };
    let subscription = validate(push, body)?;
    if !state
        .store
        .set_push_subscription(&owner, &credential, &subscription)
        .await?
    {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "remembered_device_required",
            "Turn on Stay signed in on this device first",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Remove this browser's subscription (also when there is none).
pub async fn unsubscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, Error> {
    enabled(&state)?;
    let owner = browser::owner(&state, &headers).await?;
    let credential = browser::credential(&headers)?;
    state
        .store
        .delete_push_subscription(&owner, &credential)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What needs the owner now, for the app after a notification tap: the
/// conversations with a pending approval, newest first. Signed-in owner only;
/// nothing of this is ever in a push.
pub async fn needs_you(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    enabled(&state)?;
    let owner = browser::owner(&state, &headers).await?;
    let items = state
        .store
        .owner_pending_approvals(&owner, 10)
        .await
        .map_err(|_| Error(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "Try again"))?
        .into_iter()
        .map(|item| {
            serde_json::json!({
                "kind": "approval",
                "conversation_id": item.conversation_id.to_string(),
                "created_at_ms": item.created_at_ms,
            })
        })
        .collect::<Vec<_>>();
    Ok(no_store(Json(serde_json::json!({ "items": items }))))
}

#[cfg(test)]
#[path = "push_http_tests.rs"]
mod tests;
