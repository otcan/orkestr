//! Web Push subscriptions bound to remembered browser devices (app lane A3).
//! A browser can subscribe only from a live remembered sign-in; revoking the
//! device, signing out of it or changing the password removes the
//! subscription. Pushes carry no payload, so nothing here holds message data.
use super::{db, digest, Result, Store};
use orkestr_v2_contracts::OwnerId;

/// A browser's push subscription as the Push API reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// One device's subscription, for the sender.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicePush {
    pub device_id: String,
    pub subscription: PushSubscription,
}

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
    subscription.endpoint.starts_with("https://")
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
    /// sessions cannot subscribe) or the subscription is malformed.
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
            "INSERT INTO push_subscriptions(device_id,endpoint,p256dh,auth,created_at)
             VALUES(?,?,?,?,unixepoch())
             ON CONFLICT(device_id) DO UPDATE SET endpoint=excluded.endpoint,
               p256dh=excluded.p256dh, auth=excluded.auth, created_at=excluded.created_at,
               last_ok_at=NULL, last_error=NULL",
        )
        .bind(&device)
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

    /// The owner's subscriptions on live devices, for the sender.
    pub async fn push_targets(&self, owner: &OwnerId) -> Result<Vec<DevicePush>> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT p.device_id,p.endpoint,p.p256dh,p.auth FROM push_subscriptions p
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
            .map(|(device_id, endpoint, p256dh, auth)| DevicePush {
                device_id,
                subscription: PushSubscription {
                    endpoint,
                    p256dh,
                    auth,
                },
            })
            .collect())
    }

    /// Record a delivery outcome. `gone` (the push service answered 404/410)
    /// deletes the subscription; `error` is a short fixed code, never a body.
    pub async fn record_push_result(
        &self,
        device_id: &str,
        error: Option<&str>,
        gone: bool,
    ) -> Result<()> {
        if gone {
            sqlx::query("DELETE FROM push_subscriptions WHERE device_id=?")
                .bind(device_id)
                .execute(&self.pool)
                .await
                .map_err(db)?;
            return Ok(());
        }
        let error = error.map(|code| code.chars().take(64).collect::<String>());
        sqlx::query(
            "UPDATE push_subscriptions SET last_ok_at=CASE WHEN ? IS NULL THEN unixepoch() ELSE last_ok_at END,
               last_error=? WHERE device_id=?",
        )
        .bind(&error)
        .bind(&error)
        .bind(device_id)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "push_subscriptions_tests.rs"]
mod tests;
