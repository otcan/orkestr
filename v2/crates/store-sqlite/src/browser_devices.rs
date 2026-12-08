//! Remembered browser devices (app lane A2): an opt-in sign-in that lasts longer
//! than the fixed browser session, renews while used, stops at a hard cap, and
//! can be listed and revoked. The token itself only ever exists in the
//! HttpOnly cookie; this module stores its SHA-256 like every session.
use super::{db, digest, Result, Store};
use orkestr_v2_contracts::OwnerId;
use uuid::Uuid;

/// Lifetimes of a remembered device, in seconds. The defaults are a proposal
/// (30 days sliding, 180 days hard cap, renewed at most hourly).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevicePolicy {
    pub sliding_secs: i64,
    pub hard_cap_secs: i64,
    pub renew_after_secs: i64,
}
impl Default for DevicePolicy {
    fn default() -> Self {
        Self {
            sliding_secs: 30 * 86_400,
            hard_cap_secs: 180 * 86_400,
            renew_after_secs: 3_600,
        }
    }
}
impl DevicePolicy {
    /// A usable policy: at least an hour, a cap no shorter than the sliding
    /// window, and a renewal interval inside it.
    pub fn validated(self) -> Option<Self> {
        (self.sliding_secs >= 3_600
            && self.hard_cap_secs >= self.sliding_secs
            && self.renew_after_secs >= 60
            && self.renew_after_secs < self.sliding_secs)
            .then_some(self)
    }
}

/// Down-step of migration 0107 for the DDL-only rollback path, which the
/// operator's rollback tool owns (this crate never runs it). Run the check and
/// the DDL in one `BEGIN IMMEDIATE` transaction and refuse unless the check is
/// 0: `auth_sessions` keeps a remembered device's long-lived browser session,
/// and an older server could neither list nor revoke it as a device. On refusal
/// nothing is changed; the owner's devices must be handled first. The check
/// also counts 0108's `push_subscriptions` table while it exists: it
/// references `browser_devices`, so 0108 must be undone first
/// (`push_subscriptions::ROLLBACK_0108_*`), never the other way round.
pub const ROLLBACK_0107_CHECK: &str = "SELECT (SELECT count(*) FROM browser_devices) + (SELECT count(*) FROM browser_device_sessions) + (SELECT count(*) FROM sqlite_master WHERE type='table' AND name='push_subscriptions')";
/// The DDL of the 0107 down-step; only after `ROLLBACK_0107_CHECK` returned 0.
pub const ROLLBACK_0107_DDL: &str = "DROP TABLE browser_device_sessions;
DROP TABLE browser_devices;
DELETE FROM _sqlx_migrations WHERE version=107;";

/// One listed device. No token, hash or network address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserDevice {
    pub id: String,
    pub label: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    pub current: bool,
}

/// A short printable label; anything else becomes "Browser".
pub fn device_label(raw: &str) -> String {
    let label: String = raw.trim().chars().take(64).collect();
    if label.is_empty() || label.chars().any(char::is_control) {
        "Browser".to_owned()
    } else {
        label
    }
}

impl Store {
    /// Like `save_verified_session`, for an opt-in remembered browser sign-in:
    /// the password fence, then a new device and its first session.
    /// `None` when the password changed meanwhile.
    pub async fn save_verified_device_session(
        &self,
        token: &str,
        owner: &OwnerId,
        expected_hash: &str,
        label: &str,
        policy: DevicePolicy,
    ) -> Result<Option<String>> {
        let policy = policy
            .validated()
            .ok_or_else(|| db("invalid device policy"))?;
        if !token.starts_with("browser:") {
            return Err(db("device sessions are browser sessions"));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let current: Option<String> =
            sqlx::query_scalar("SELECT password_hash FROM owners WHERE id=?")
                .bind(owner.to_string())
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        if current.as_deref() != Some(expected_hash) {
            return Ok(None);
        }
        sqlx::query("DELETE FROM auth_sessions WHERE expires_at<=unixepoch()")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO browser_devices(id,owner_id,label,created_at,last_seen_at,expires_at,hard_expires_at)
             VALUES(?,?,?,unixepoch(),unixepoch(),unixepoch()+?,unixepoch()+?)",
        )
        .bind(&id)
        .bind(owner.to_string())
        .bind(device_label(label))
        .bind(policy.sliding_secs)
        .bind(policy.hard_cap_secs)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query(
            "INSERT INTO auth_sessions(token_hash,owner_id,expires_at,kind)
             VALUES(?,?,unixepoch()+?,'browser')",
        )
        .bind(digest(token))
        .bind(owner.to_string())
        .bind(policy.sliding_secs)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("INSERT INTO browser_device_sessions(token_hash,device_id) VALUES(?,?)")
            .bind(digest(token))
            .bind(&id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(Some(id))
    }

    /// Seconds the cookie may live from now, for a live remembered session.
    /// Renews the session and its device to the sliding window (never past the
    /// hard cap) when the device was last seen at least `renew_after_secs` ago. `None` for a session without a device, or one that ended.
    pub async fn renew_device_session(
        &self,
        token: &str,
        policy: DevicePolicy,
    ) -> Result<Option<i64>> {
        let policy = policy
            .validated()
            .ok_or_else(|| db("invalid device policy"))?;
        const LIVE: &str = "SELECT l.device_id, s.expires_at-unixepoch(),
               d.last_seen_at <= unixepoch()-? FROM auth_sessions s
             JOIN browser_device_sessions l ON l.token_hash=s.token_hash
             JOIN browser_devices d ON d.id=l.device_id AND d.owner_id=s.owner_id
             WHERE s.token_hash=? AND s.kind='browser' AND s.expires_at>unixepoch()
               AND d.revoked_at IS NULL AND d.expires_at>unixepoch()
               AND d.hard_expires_at>unixepoch()";
        // Read-only unless a renewal is due: ordinary requests never write.
        let row: Option<(String, i64, bool)> = sqlx::query_as(LIVE)
            .bind(policy.renew_after_secs)
            .bind(digest(token))
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?;
        match row {
            None => return Ok(None),
            Some((_, remaining, false)) => return Ok(Some(remaining)),
            Some((_, _, true)) => {}
        }
        // Due: recheck everything under the write lock, so a session or device
        // revoked, expired or capped meanwhile is never extended or recreated.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let row: Option<(String, i64, bool)> = sqlx::query_as(LIVE)
            .bind(policy.renew_after_secs)
            .bind(digest(token))
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
        let device = match row {
            None => return Ok(None),
            Some((_, remaining, false)) => return Ok(Some(remaining)),
            Some((device, _, true)) => device,
        };
        sqlx::query(
            "UPDATE browser_devices SET last_seen_at=unixepoch(),
               expires_at=min(unixepoch()+?, hard_expires_at)
             WHERE id=? AND revoked_at IS NULL",
        )
        .bind(policy.sliding_secs)
        .bind(&device)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query(
            "UPDATE auth_sessions SET expires_at=(SELECT expires_at FROM browser_devices WHERE id=?)
             WHERE token_hash=? AND expires_at>unixepoch()",
        )
        .bind(&device)
        .bind(digest(token))
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        let remaining: i64 = sqlx::query_scalar(
            "SELECT expires_at-unixepoch() FROM auth_sessions WHERE token_hash=?",
        )
        .bind(digest(token))
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(Some(remaining))
    }

    /// The owner's live remembered devices, newest first; `current` marks the
    /// one this token belongs to.
    pub async fn list_devices(&self, owner: &OwnerId, token: &str) -> Result<Vec<BrowserDevice>> {
        let current: Option<String> = sqlx::query_scalar(
            "SELECT l.device_id FROM browser_device_sessions l
             JOIN auth_sessions s ON s.token_hash=l.token_hash
             WHERE l.token_hash=? AND s.owner_id=?",
        )
        .bind(digest(token))
        .bind(owner.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .flatten();
        let rows: Vec<(String, String, i64, i64, i64)> = sqlx::query_as(
            "SELECT id,label,created_at,last_seen_at,expires_at FROM browser_devices
             WHERE owner_id=? AND revoked_at IS NULL AND expires_at>unixepoch()
             ORDER BY created_at DESC, id",
        )
        .bind(owner.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, label, created_at, last_seen_at, expires_at)| BrowserDevice {
                    current: current.as_deref() == Some(id.as_str()),
                    id,
                    label,
                    created_at,
                    last_seen_at,
                    expires_at,
                },
            )
            .collect())
    }

    /// Revoke one of the owner's devices and end its sessions. `false` when the
    /// device is unknown, another owner's, or already revoked.
    pub async fn revoke_device(&self, owner: &OwnerId, id: &str) -> Result<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let changed = sqlx::query(
            "UPDATE browser_devices SET revoked_at=unixepoch() WHERE id=? AND owner_id=? AND revoked_at IS NULL",
        )
        .bind(id)
        .bind(owner.to_string())
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if changed == 1 {
            // Its push subscription ends with it (A3).
            sqlx::query("DELETE FROM push_subscriptions WHERE device_id=?")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            sqlx::query("DELETE FROM auth_sessions WHERE owner_id=? AND token_hash IN (SELECT token_hash FROM browser_device_sessions WHERE device_id=?)")
                .bind(owner.to_string())
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
#[path = "browser_devices_tests.rs"]
mod tests;
