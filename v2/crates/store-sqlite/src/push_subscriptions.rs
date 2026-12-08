//! Web Push subscriptions bound to remembered browser devices (app lane A3).
//! A browser can subscribe only from a live remembered sign-in; revoking the
//! device, signing out of it or changing the password removes the
//! subscription. Pushes carry no payload, so nothing here holds message data.
use super::{db, digest, Result, Store};
use orkestr_v2_contracts::OwnerId;

/// A browser's push subscription as the Push API reports it. The endpoint
/// URL is a bearer capability and the keys encrypt for the browser, so
/// `Debug` shows only the push service host.
#[derive(Clone, PartialEq, Eq)]
pub struct PushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// The authority of an `https://` endpoint (between the scheme and the first
/// `/`, `?` or `#`), or "".
fn authority(endpoint: &str) -> &str {
    endpoint
        .strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .unwrap_or("")
}

impl std::fmt::Debug for PushSubscription {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never a user name or password, even of an endpoint `valid` refused.
        let host = authority(&self.endpoint).rsplit('@').next().unwrap_or("");
        formatter
            .debug_struct("PushSubscription")
            .field("host", &host)
            .finish_non_exhaustive()
    }
}

/// One device's subscription as it was read for a dispatch. A delivery
/// outcome is recorded against exactly this subscription: once it is
/// replaced, removed or subscribed again, the outcome changes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicePush {
    pub device_id: String,
    pub subscription: PushSubscription,
    /// Random id of this stored subscription: new on every subscribe that
    /// changes it or re-creates it, kept when the same one is sent again.
    pub generation: String,
    /// When this generation was stored (information only).
    pub subscribed_at: i64,
}

/// Why a delivery failed, as a fixed code (never a response body or URL).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushFailure {
    /// 401/403: the push service refused the VAPID authorization.
    Unauthorized,
    /// 400/413: the push service refused the request itself.
    Rejected,
    /// 429.
    RateLimited,
    /// 5xx.
    ServiceError,
    Timeout,
    Network,
    /// The endpoint host is not on the push service allowlist.
    HostNotAllowed,
}

impl PushFailure {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Rejected => "rejected",
            Self::RateLimited => "rate_limited",
            Self::ServiceError => "service_error",
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::HostNotAllowed => "host_not_allowed",
        }
    }
}

/// The outcome of one delivery attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Delivered,
    /// 404/410: the subscription no longer exists at the push service.
    Gone,
    Failed(PushFailure),
}

/// Matches the stored row of exactly one dispatched subscription (two
/// parameters: device id and generation).
const SAME_GENERATION: &str = "device_id=? AND generation=?";

/// Down-step of migration 0108 for the operator's DDL-only rollback tool
/// (never run by this crate): refuse unless the check is 0.
pub const ROLLBACK_0108_CHECK: &str = "SELECT count(*) FROM push_subscriptions";
pub const ROLLBACK_0108_DDL: &str = "DROP TABLE push_subscriptions;
DELETE FROM _sqlx_migrations WHERE version=108;";

const LIVE_DEVICE: &str = "SELECT l.device_id FROM auth_sessions s
     JOIN browser_device_sessions l ON l.token_hash=s.token_hash
     JOIN browser_devices d ON d.id=l.device_id AND d.owner_id=s.owner_id
     WHERE s.token_hash=? AND s.owner_id=? AND s.kind='browser' AND s.expires_at>unixepoch()
       AND d.revoked_at IS NULL AND d.expires_at>unixepoch()";

fn valid(subscription: &PushSubscription) -> bool {
    let host_part = authority(&subscription.endpoint);
    subscription.endpoint.starts_with("https://")
        // A host, and no user name or password in the URL.
        && !host_part.is_empty()
        && !host_part.contains('@')
        && (1..=2048).contains(&subscription.endpoint.len())
        && (1..=256).contains(&subscription.p256dh.len())
        && (1..=64).contains(&subscription.auth.len())
        && [
            &subscription.endpoint,
            &subscription.p256dh,
            &subscription.auth,
        ]
        .iter()
        .all(|value| !value.chars().any(char::is_control))
}

impl Store {
    /// Store or replace this remembered device's subscription. `false` when the
    /// token is not a live remembered sign-in of `owner` (ordinary 12 h
    /// sessions cannot subscribe) or the subscription is malformed. The same
    /// subscription sent again (browsers do so on every start) keeps the
    /// stored row, its generation and its delivery status.
    pub async fn set_push_subscription(
        &self,
        owner: &OwnerId,
        token: &str,
        subscription: &PushSubscription,
    ) -> Result<bool> {
        if !valid(subscription) {
            return Ok(false);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let device: Option<String> = sqlx::query_scalar(LIVE_DEVICE)
            .bind(digest(token))
            .bind(owner.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
        let Some(device) = device else {
            return Ok(false);
        };
        sqlx::query(
            "INSERT INTO push_subscriptions(device_id,generation,endpoint,p256dh,auth,created_at)
             VALUES(?,?,?,?,?,unixepoch())
             ON CONFLICT(device_id) DO UPDATE SET generation=excluded.generation,
               endpoint=excluded.endpoint, p256dh=excluded.p256dh, auth=excluded.auth,
               created_at=excluded.created_at,
               last_ok_at=NULL, last_error=NULL
             WHERE push_subscriptions.endpoint IS NOT excluded.endpoint
               OR push_subscriptions.p256dh IS NOT excluded.p256dh
               OR push_subscriptions.auth IS NOT excluded.auth",
        )
        .bind(&device)
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .bind(&subscription.endpoint)
        .bind(&subscription.p256dh)
        .bind(&subscription.auth)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(true)
    }

    /// Whether this browser's remembered device has a subscription (never the
    /// endpoint itself).
    pub async fn has_push_subscription(&self, owner: &OwnerId, token: &str) -> Result<bool> {
        let count: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM push_subscriptions WHERE device_id IN ({LIVE_DEVICE})"
        ))
        .bind(digest(token))
        .bind(owner.to_string())
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(count == 1)
    }

    /// Remove this browser's subscription. `false` when there was none.
    pub async fn delete_push_subscription(&self, owner: &OwnerId, token: &str) -> Result<bool> {
        let removed = sqlx::query(&format!(
            "DELETE FROM push_subscriptions WHERE device_id IN ({LIVE_DEVICE})"
        ))
        .bind(digest(token))
        .bind(owner.to_string())
        .execute(&self.pool)
        .await
        .map_err(db)?
        .rows_affected();
        Ok(removed == 1)
    }

    /// The owner's subscriptions on live devices, for the sender. The sender
    /// checks each one again with `push_target_is_current` right before it
    /// dispatches.
    pub async fn push_targets(&self, owner: &OwnerId) -> Result<Vec<DevicePush>> {
        let rows: Vec<(String, String, String, String, String, i64)> = sqlx::query_as(
            "SELECT p.device_id,p.generation,p.endpoint,p.p256dh,p.auth,p.created_at FROM push_subscriptions p
             JOIN browser_devices d ON d.id=p.device_id
             WHERE d.owner_id=? AND d.revoked_at IS NULL AND d.expires_at>unixepoch()
             ORDER BY p.device_id",
        )
        .bind(owner.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(
                |(device_id, generation, endpoint, p256dh, auth, subscribed_at)| DevicePush {
                    device_id,
                    subscription: PushSubscription {
                        endpoint,
                        p256dh,
                        auth,
                    },
                    generation,
                    subscribed_at,
                },
            )
            .collect())
    }

    /// Whether `target` is still this exact subscription on a live device of
    /// `owner` (checked right before a dispatch).
    pub async fn push_target_is_current(
        &self,
        owner: &OwnerId,
        target: &DevicePush,
    ) -> Result<bool> {
        let found: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM push_subscriptions WHERE {SAME_GENERATION}
               AND device_id IN (SELECT id FROM browser_devices WHERE owner_id=?
                 AND revoked_at IS NULL AND expires_at>unixepoch())"
        ))
        .bind(&target.device_id)
        .bind(&target.generation)
        .bind(owner.to_string())
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(found == 1)
    }

    /// Record a delivery outcome for exactly the dispatched subscription.
    /// `Gone` deletes it; a failure stores its fixed code. If the device has
    /// meanwhile replaced, removed or re-created its subscription, nothing
    /// changes. Returns whether the subscription was still the same.
    pub async fn record_push_result(
        &self,
        target: &DevicePush,
        outcome: PushOutcome,
    ) -> Result<bool> {
        let sql = match outcome {
            PushOutcome::Gone => format!("DELETE FROM push_subscriptions WHERE {SAME_GENERATION}"),
            PushOutcome::Delivered => format!(
                "UPDATE push_subscriptions SET last_ok_at=unixepoch(), last_error=NULL WHERE {SAME_GENERATION}"
            ),
            PushOutcome::Failed(_) => {
                format!("UPDATE push_subscriptions SET last_error=? WHERE {SAME_GENERATION}")
            }
        };
        let mut query = sqlx::query(&sql);
        if let PushOutcome::Failed(failure) = outcome {
            // The fixed code is bound, never formatted into the statement.
            query = query.bind(failure.code());
        }
        let changed = query
            .bind(&target.device_id)
            .bind(&target.generation)
            .execute(&self.pool)
            .await
            .map_err(db)?
            .rows_affected();
        Ok(changed == 1)
    }

    /// Remove the subscriptions of revoked or expired devices. Devices are
    /// marked, not deleted, so the foreign key never removes these rows; the
    /// server runs this at start and then periodically. Returns how many
    /// subscriptions were removed.
    pub async fn sweep_push_subscriptions(&self) -> Result<u64> {
        Ok(sqlx::query(
            "DELETE FROM push_subscriptions WHERE device_id IN
               (SELECT id FROM browser_devices WHERE revoked_at IS NOT NULL OR expires_at<=unixepoch())",
        )
        .execute(&self.pool)
        .await
        .map_err(db)?
        .rows_affected())
    }

    /// Remove every subscription: they were made under a VAPID key this
    /// installation no longer has, so every push to them would be refused.
    pub async fn clear_push_subscriptions(&self) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM push_subscriptions")
            .execute(&self.pool)
            .await
            .map_err(db)?
            .rows_affected())
    }
}

#[cfg(test)]
#[path = "push_subscriptions_tests.rs"]
mod tests;
