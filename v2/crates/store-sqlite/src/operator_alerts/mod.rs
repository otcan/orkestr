use super::*;
use orkestr_v2_contracts::operator_alerts::{
    AlertEvent, AlertSnapshot, AlertState, AlertTotals, OperatorAlert, Severity, BATCH_MAX,
    LIST_MAX,
};

pub mod rollback;
mod validation;

const RECEIPT_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const RETENTION_MS: i64 = 14 * 24 * 60 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;
pub const WRITE_LIMIT: i64 = 1200;
const RETAIN_MAX: i64 = 2000;

#[derive(Debug)]
pub enum WriteError {
    Unauthorized,
    RateLimited,
    Store(StoreError),
}

impl From<StoreError> for WriteError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl Store {
    pub async fn write_operator_alerts(
        &self,
        bearer: &str,
        events: &[AlertEvent],
    ) -> std::result::Result<usize, WriteError> {
        let now = crate::conversation_resources::now_ms();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let owner: String = sqlx::query_scalar(
            "SELECT owner_id FROM service_credentials WHERE token_hash=? AND purpose='alerts'
             AND conversation_scope IS NULL AND revoked=0 AND expires_at>unixepoch()",
        )
        .bind(digest(bearer))
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or(WriteError::Unauthorized)?;

        if events.is_empty() || events.len() > BATCH_MAX {
            return Err(StoreError::Invalid.into());
        }
        sqlx::query("DELETE FROM operator_alert_receipts WHERE owner_id=? AND received_ms<?")
            .bind(&owner)
            .bind(now - RECEIPT_RETENTION_MS)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let recent: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM operator_alert_receipts WHERE owner_id=? AND received_ms>?",
        )
        .bind(&owner)
        .bind(now - HOUR_MS)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let mut accepted = 0;
        for event in events {
            let action_item = validation::validate(event, now)?;
            let inserted = sqlx::query(
                "INSERT INTO operator_alert_receipts(owner_id,event_key,received_ms) VALUES(?,?,?)
                 ON CONFLICT(owner_id,event_key) DO NOTHING",
            )
            .bind(&owner)
            .bind(event_key(event))
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
            if inserted == 0 {
                continue;
            }
            accepted += 1;
            if recent + accepted as i64 > WRITE_LIMIT {
                return Err(WriteError::RateLimited);
            }
            upsert(&mut tx, &owner, event, action_item, now).await?;
        }
        if accepted != 0 {
            prune(&mut tx, &owner, now).await?;
        }
        tx.commit().await.map_err(db)?;
        Ok(accepted)
    }

    pub async fn operator_alerts(
        &self,
        browser: &str,
    ) -> std::result::Result<AlertSnapshot, WriteError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner: String = sqlx::query_scalar(
            "SELECT owner_id FROM auth_sessions WHERE token_hash=? AND kind='browser' AND expires_at>unixepoch()",
        )
        .bind(digest(browser))
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or(WriteError::Unauthorized)?;
        let (firing_action, firing, resolved): (u32, u32, u32) = sqlx::query_as(
            "SELECT count(*) FILTER(WHERE state='firing' AND action_item=1 AND severity IN ('warn','crit')),
                    count(*) FILTER(WHERE state='firing'), count(*) FILTER(WHERE state='resolved')
             FROM operator_alerts WHERE owner_id=?",
        )
        .bind(&owner)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let rows = sqlx::query(
            "SELECT id,source,name,severity,state,action_item,case_id,title,what,impact,action,link,
                    first_seen,last_seen,count,resolved_at,updated_ms
             FROM operator_alerts WHERE owner_id=? ORDER BY state,last_seen DESC,id LIMIT ?",
        )
        .bind(&owner)
        .bind(LIST_MAX as i64)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(AlertSnapshot {
            truncated: (firing + resolved) as usize > rows.len(),
            totals: AlertTotals {
                firing_action,
                firing,
                resolved,
            },
            alerts: rows.into_iter().map(read_alert).collect(),
        })
    }
}

fn event_key(event: &AlertEvent) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for field in [&event.source, &event.name, &event.event_id] {
        hash.update(field.as_bytes());
        // Validated single-line text excludes the separator.
        hash.update([0]);
    }
    hash.finalize().to_vec()
}

async fn upsert(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    owner: &str,
    event: &AlertEvent,
    action_item: bool,
    now: i64,
) -> Result<()> {
    let at = event.occurred_at.unwrap_or(now);
    let severity = event.severity.as_str();
    sqlx::query(include_str!("upsert.sql"))
        .bind(Uuid::new_v4().to_string())
        .bind(owner)
        .bind(&event.source)
        .bind(&event.name)
        .bind(severity)
        .bind(severity)
        .bind(action_item)
        .bind(&event.case_id)
        .bind(&event.title)
        .bind(&event.what)
        .bind(&event.impact)
        .bind(&event.action)
        .bind(&event.link)
        .bind(event.first_seen.unwrap_or(at))
        .bind(at)
        .bind(severity)
        .bind(at)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    Ok(())
}

async fn prune(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>, owner: &str, now: i64) -> Result<()> {
    sqlx::query(
        "DELETE FROM operator_alerts WHERE owner_id=? AND state='resolved' AND resolved_at<?",
    )
    .bind(owner)
    .bind(now - RETENTION_MS)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    sqlx::query(
        "DELETE FROM operator_alerts WHERE id IN (SELECT id FROM operator_alerts WHERE owner_id=?
         ORDER BY state,last_seen DESC,id LIMIT -1 OFFSET ?)",
    )
    .bind(owner)
    .bind(RETAIN_MAX)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    Ok(())
}

fn read_alert(row: sqlx::sqlite::SqliteRow) -> OperatorAlert {
    let severity = match row.get::<&str, _>("severity") {
        "info" => Severity::Info,
        "warn" => Severity::Warn,
        "crit" => Severity::Crit,
        _ => Severity::Ok,
    };
    OperatorAlert {
        id: row.get("id"),
        source: row.get("source"),
        name: row.get("name"),
        severity,
        state: if row.get::<&str, _>("state") == "firing" {
            AlertState::Firing
        } else {
            AlertState::Resolved
        },
        action_item: row.get("action_item"),
        case_id: row.get("case_id"),
        title: row.get("title"),
        what: row.get("what"),
        impact: row.get("impact"),
        action: row.get("action"),
        link: row.get("link"),
        first_seen: row.get("first_seen"),
        last_seen: row.get("last_seen"),
        count: row.get::<i64, _>("count") as u64,
        resolved_at: row.get("resolved_at"),
        updated_ms: row.get("updated_ms"),
    }
}

#[cfg(test)]
mod tests;
