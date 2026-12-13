//! Watching never confers a desktop grant. The existing reservation remains
//! the single fence for new steps. Only the authenticated owner can lift an
//! owner-initiated pause, and only the original binding can get the desk back.
use super::desktop_reservations::{desk_reservations, write_claim, Claim};
use super::desktop_sharing::shared;
use super::desktops::binding;
use super::*;
use crate::Store;
use orkestr_v2_contracts::*;
use serde_json::{json, Value};
use uuid::Uuid;

const CHANGED: ResourceError = ResourceError::Conflict("desktop_control_changed");
// This handoff is explicitly released. A timer or a disconnected viewer
// must never silently return input to a chat.
const UNTIL_RELEASE: i64 = 253_402_300_799_999;

#[derive(sqlx::FromRow)]
struct Hold {
    mode: String,
    control_id: String,
    conversation_id: String,
    binding_revision: i64,
    grant_generation: i64,
}

async fn hold(tx: &mut Tx<'_>, owner: &OwnerId, slug: &str) -> Result<Option<Hold>> {
    sqlx::query_as("SELECT * FROM desktop_owner_controls WHERE owner_id=? AND desktop_slug=?")
        .bind(owner.to_string())
        .bind(slug)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)
}
type Tx<'a> = Transaction<'a, Sqlite>;

pub(super) async fn unlocked(tx: &mut Tx<'_>, owner: &OwnerId, slug: &str) -> Result<()> {
    if hold(tx, owner, slug).await?.is_some() {
        return Err(ResourceError::Conflict("desktop_owner_control"));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Task {
    conversation_id: String,
    since_ms: i64,
    kind: String,
    chat: Option<String>,
}

struct Snapshot {
    task: Task,
    id: ConversationId,
    held: Option<Hold>,
    revision: i64,
    generation: i64,
    can_return: bool,
    version: String,
    active: bool,
    last_step_ms: Option<i64>,
}

async fn snapshot(
    tx: &mut Tx<'_>,
    owner: &OwnerId,
    slug: &str,
    now: i64,
) -> Result<Option<Snapshot>> {
    let task: Option<Task> = sqlx::query_as(
        "SELECT r.conversation_id,r.since_ms,r.kind,d.name AS chat
        FROM desktop_reservations r LEFT JOIN conversation_directory d
          ON d.owner_id=r.owner_id AND d.conversation_id=r.conversation_id
        WHERE r.owner_id=? AND r.desktop_slug=? AND r.until_ms>? AND r.kind IN ('task','owner_handoff')",
    ).bind(owner.to_string()).bind(slug).bind(now).fetch_optional(&mut **tx).await.map_err(unavailable)?;
    let Some(task) = task else { return Ok(None) };
    let id = ConversationId(task.conversation_id.parse().map_err(unavailable)?);
    let held = hold(tx, owner, slug).await?;
    if let Some(h) = &held {
        if h.conversation_id != task.conversation_id || task.kind != "owner_handoff" {
            return Err(CHANGED);
        }
    }
    let bound = binding(tx, &id).await?;
    let (revision, generation) = bound
        .as_ref()
        .map_or((0, 0), |b| (b.revision, b.grant_generation));
    let granted = bound.as_ref().is_some_and(|b| b.grant_issued);
    let eligible = granted
        && (bound
            .as_ref()
            .is_some_and(|b| b.desktop_slugs.iter().any(|s| s == slug))
            || shared(tx, owner).await?);
    let can_return = eligible
        && held.as_ref().is_some_and(|h| {
            h.mode == "owner" && h.binding_revision == revision && h.grant_generation == generation
        });
    let version = crate::digest(
        &serde_json::to_string(&(
            owner,
            slug,
            &id,
            task.since_ms,
            &task.kind,
            held.as_ref().map(|h| &h.control_id),
            revision,
            generation,
            eligible,
        ))
        .map_err(unavailable)?,
    );
    let (active,last_step_ms): (bool,Option<i64>) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM desktop_leases WHERE owner_id=?1 AND desktop_slug=?2 AND state='active' AND expires_at_ms>?3),
        (SELECT ended_at_ms FROM desktop_leases WHERE owner_id=?1 AND desktop_slug=?2 AND conversation_id=?4
         AND state='released' ORDER BY row_sequence DESC LIMIT 1)",
    ).bind(owner.to_string()).bind(slug).bind(now).bind(id.to_string()).fetch_one(&mut **tx).await.map_err(unavailable)?;
    Ok(Some(Snapshot {
        task,
        id,
        held,
        revision,
        generation,
        can_return,
        version,
        active,
        last_step_ms,
    }))
}

impl Snapshot {
    fn view(&self) -> Value {
        let mode = self
            .held
            .as_ref()
            .map_or(self.task.kind.as_str(), |h| h.mode.as_str());
        json!({"mode":mode,"chat":self.task.chat,"conversation_id":self.id,
            "version":self.version,"step_active":self.active,
            "last_step_ended_ms":self.last_step_ms,"can_return":self.can_return})
    }

    async fn transition(
        &self,
        tx: &mut Tx<'_>,
        owner: &OwnerId,
        slug: &str,
        op: &str,
        now: i64,
    ) -> Result<()> {
        let mode = self
            .held
            .as_ref()
            .map_or(self.task.kind.as_str(), |h| h.mode.as_str());
        match (mode, op) {
            ("task", "take" | "stop") | ("owner", "stop") => {
                let next = if op == "stop" { "stopped" } else { "owner" };
                // The in-flight step retains its own fence and normal release.
                // Acquires preparing at the broker recheck this before commit.
                write_claim(
                    tx,
                    owner,
                    slug,
                    Claim {
                        kind: DesktopReservationKind::OwnerHandoff,
                        conversation: &self.id,
                        since_ms: now,
                        until_ms: UNTIL_RELEASE,
                        reserved_until_ms: None,
                    },
                    now,
                )
                .await?;
                sqlx::query("INSERT INTO desktop_owner_controls(owner_id,desktop_slug,conversation_id,control_id,mode,binding_revision,grant_generation,since_ms)
                    VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(owner_id,desktop_slug) DO UPDATE SET mode=excluded.mode,control_id=excluded.control_id")
                    .bind(owner.to_string()).bind(slug).bind(self.id.to_string()).bind(Uuid::new_v4().to_string())
                    .bind(next).bind(self.revision).bind(self.generation).bind(now).execute(&mut **tx).await.map_err(unavailable)?;
            }
            ("owner", "return") if self.can_return && !self.active => {
                let viewer = desk_reservations(tx, owner, slug, &self.id, now)
                    .await?
                    .viewer;
                let end = viewer.map_or(now + DESK_TASK_GRACE_MS, |v| {
                    v.until_ms.max(now + DESK_TASK_GRACE_MS)
                });
                write_claim(
                    tx,
                    owner,
                    slug,
                    Claim {
                        kind: DesktopReservationKind::Task,
                        conversation: &self.id,
                        // A pending step can resume only this exact handoff.
                        since_ms: self.task.since_ms,
                        until_ms: end,
                        reserved_until_ms: Some(end),
                    },
                    now,
                )
                .await?;
                clear_hold(tx, owner, slug).await?;
            }
            ("stopped", "release") | ("owner", "release") if !self.active => {
                sqlx::query("DELETE FROM desktop_reservations WHERE owner_id=? AND desktop_slug=? AND kind='owner_handoff'")
                    .bind(owner.to_string()).bind(slug).execute(&mut **tx).await.map_err(unavailable)?;
                clear_hold(tx, owner, slug).await?;
            }
            _ => return Err(CHANGED),
        }
        Ok(())
    }
}

async fn clear_hold(tx: &mut Tx<'_>, owner: &OwnerId, slug: &str) -> Result<()> {
    sqlx::query("DELETE FROM desktop_owner_controls WHERE owner_id=? AND desktop_slug=?")
        .bind(owner.to_string())
        .bind(slug)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

impl Store {
    pub async fn check_desktop_renewal(
        &self,
        caller: DesktopCaller<'_>,
        conversation: &ConversationId,
        slug: &str,
    ) -> Result<()> {
        let (mut tx, owner) = self.desktop_scope(caller, conversation, false).await?;
        unlocked(&mut tx, &owner, slug).await?;
        tx.commit().await.map_err(unavailable)
    }

    pub async fn desktop_watch_control(
        &self,
        credential: &str,
        owner: &OwnerId,
        slug: &str,
        change: Option<(&str, &str)>,
    ) -> Result<Value> {
        if !desktop_slug_valid(slug) {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self
            .owner_desk_scope(credential, owner, change.is_some())
            .await?;
        let browser: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE token_hash=? AND owner_id=? AND kind='browser' AND service_credential_id IS NULL AND expires_at>unixepoch())")
            .bind(crate::digest(credential)).bind(owner.to_string()).fetch_one(&mut *tx).await.map_err(unavailable)?;
        if !browser {
            return Err(ResourceError::Unauthorized);
        }
        let now = now_ms();
        let mut state = snapshot(&mut tx, owner, slug, now).await?;
        if let Some((op, version)) = change {
            let current = state
                .as_ref()
                .filter(|s| s.version == version)
                .ok_or(CHANGED)?;
            current.transition(&mut tx, owner, slug, op, now).await?;
            state = snapshot(&mut tx, owner, slug, now).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(state
            .as_ref()
            .map_or_else(|| json!({"mode":"idle"}), Snapshot::view))
    }

    /// Repair a short task reservation inside its current viewing window.
    /// No new task, lease, share, login, owner handback or run is created.
    pub async fn refresh_watched_task(
        &self,
        caller: DesktopCaller<'_>,
        conversation: &ConversationId,
        slug: &str,
        since_ms: i64,
    ) -> Result<DesktopReservationState> {
        if !desktop_slug_valid(slug) {
            return Err(ResourceError::Invalid);
        }
        let DesktopCaller::Grant(_) = caller else {
            return Err(ResourceError::Unauthorized);
        };
        let (mut tx, owner) = self.desktop_scope(caller, conversation, true).await?;
        let bound = binding(&mut tx, conversation).await?.ok_or(CHANGED)?;
        if !bound.desktop_slugs.iter().any(|s| s == slug) && !shared(&mut tx, &owner).await? {
            return Err(CHANGED);
        }
        unlocked(&mut tx, &owner, slug).await?;
        let now = now_ms();
        let current = desk_reservations(&mut tx, &owner, slug, conversation, now).await?;
        let task = current
            .claim
            .filter(|t| t.mine && t.since_ms == since_ms && t.kind == DesktopReservationKind::Task)
            .ok_or(CHANGED)?;
        let until = current.viewer.ok_or(CHANGED)?.until_ms;
        if task.reserved_until_ms.unwrap_or(0) < until {
            write_claim(
                &mut tx,
                &owner,
                slug,
                Claim {
                    kind: DesktopReservationKind::Task,
                    conversation,
                    since_ms,
                    until_ms: task.until_ms.max(until),
                    reserved_until_ms: Some(until),
                },
                now,
            )
            .await?;
        }
        let result = desk_reservations(&mut tx, &owner, slug, conversation, now)
            .await?
            .state(slug);
        tx.commit().await.map_err(unavailable)?;
        Ok(result)
    }
}
