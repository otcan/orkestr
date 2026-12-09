//! Bounded, operation-scoped physical checks before taking a writer.
use super::*;
use crate::production_runtime::fence_reason::{because, fenced};
#[path = "setup_attestation.rs"]
mod setup_attestation;
pub(crate) use setup_attestation::SetupAttestation;
#[path = "writer_handoff.rs"]
mod writer_handoff;
use std::{
    ops::Deref,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::{Duration, Instant},
};

// This is an operation deadline, not a refresh/cache interval. An expired
// proof never invokes an action and cannot be used by a later operation.
const HANDOFF: Duration = Duration::from_millis(100);
const PHYSICAL_BUDGET: Duration = Duration::from_secs(5);

pub(crate) struct WorkspaceCheck {
    owner: OwnerId,
    conversation: ConversationId,
    project: Option<(String, i64, String)>,
    installation: Option<Arc<Installation>>,
    deadline: Option<Instant>,
    /// The handoff restarted once this operation first held Core's writer
    /// (writer_handoff.rs). Shared by every proof of the same operation.
    rearmed: Arc<OnceLock<Instant>>,
    /// When the complete Root check behind this evidence began. Derived
    /// proofs keep it, so the evidence age never resets.
    evidence_at: Instant,
    /// Lent to an inner operation (a borrowed proof). Its handoff then also
    /// covers the outer operation's Root exchange and is never restarted.
    lent: AtomicBool,
    physical_deadline: Instant,
    alive: AtomicBool,
    effect: Arc<AtomicBool>,
    stamp_changed: AtomicBool,
    handoff_expired: Arc<AtomicBool>,
    #[cfg(test)]
    forced_handoff_expiry: AtomicBool,
    context: Option<(String, String, i64)>,
    retained: Option<super::filesystem::RetainedStamp>,
}

pub struct WorkspacePreflight {
    store: Store,
    proof: Arc<WorkspaceCheck>,
    owns: bool,
}
impl Deref for WorkspacePreflight {
    type Target = Store;
    fn deref(&self) -> &Store {
        &self.store
    }
}
impl Drop for WorkspacePreflight {
    fn drop(&mut self) {
        if self.owns {
            self.proof.alive.store(false, Ordering::SeqCst);
        }
    }
}
impl WorkspacePreflight {
    #[cfg(test)]
    pub(in crate::production_runtime) fn expire_terminal_handoff_for_test(&self) {
        self.proof
            .forced_handoff_expiry
            .store(true, Ordering::SeqCst);
    }

    pub(in crate::production_runtime) fn terminal_handoff_refresh_eligible(&self) -> bool {
        self.owns
            && self.proof.alive.load(Ordering::SeqCst)
            && !self.proof.effect.load(Ordering::SeqCst)
            && self.proof.handoff_expired.load(Ordering::SeqCst)
            && Instant::now() < self.proof.physical_deadline
    }

    /// Terminal takeover may cross its short handoff while validating durable
    /// predecessor evidence. The caller must first confirm SQL rollback. Only
    /// this owned, untouched proof can repeat the complete Root check, using
    /// the original physical budget and exact retained installation.
    pub(in crate::production_runtime) async fn refresh_terminal_handoff(
        self,
        store: &Store,
    ) -> Result<Option<Self>> {
        let deadline = self.proof.physical_deadline;
        let eligible = self.terminal_handoff_refresh_eligible();
        let owner = self.proof.owner.clone();
        let conversation = self.proof.conversation.clone();
        let installation = self.proof.installation.clone();
        drop(self);
        if !eligible {
            return Ok(None);
        }
        store
            .check_workspace_before_writer_until(&owner, &conversation, installation, deadline)
            .await
            .map(Some)
    }

    /// A changed directory stamp can be ordinary command output. It is never
    /// accepted as authority: discard this owned proof and repeat the complete
    /// Root check outside the writer, within the original physical budget.
    /// Borrowed proofs may be inside an already-connected Root exchange and
    /// must never acquire another Root channel here.
    pub(in crate::production_runtime) async fn refresh_before_effect(
        self,
        store: &Store,
        binding: &Binding,
    ) -> Result<Option<Self>> {
        let deadline = self.proof.physical_deadline;
        let eligible = self.owns
            && self.proof.alive.load(Ordering::SeqCst)
            && !self.proof.effect.load(Ordering::SeqCst)
            && self.proof.stamp_changed.load(Ordering::SeqCst)
            && Instant::now() < deadline;
        drop(self);
        if !eligible {
            return Ok(None);
        }
        store
            .check_workspace_before_writer_until(
                &binding.owner_id,
                &binding.conversation_id,
                None,
                deadline,
            )
            .await
            .map(Some)
    }

    /// Same operation only, after the existing transaction proved and changed
    /// supervisor ownership. Physical evidence and deadline are unchanged;
    /// the returned durable Store itself never retains this scoped proof.
    pub(in crate::production_runtime) fn after_verified_takeover(
        &self,
        store: &Store,
    ) -> Result<Self> {
        self.proof.current()?;
        let context = store.context()?;
        if context.owner != self.proof.owner {
            return Err(RuntimeStoreError::Fenced);
        }
        let proof = Arc::new(WorkspaceCheck {
            owner: self.proof.owner.clone(),
            conversation: self.proof.conversation.clone(),
            project: self.proof.project.clone(),
            installation: self.proof.installation.clone(),
            deadline: self.proof.deadline,
            rearmed: self.proof.rearmed.clone(),
            evidence_at: self.proof.evidence_at,
            lent: AtomicBool::new(self.proof.lent.load(Ordering::SeqCst)),
            physical_deadline: self.proof.physical_deadline,
            retained: self.proof.retained,
            alive: AtomicBool::new(true),
            effect: self.proof.effect.clone(),
            stamp_changed: AtomicBool::new(false),
            handoff_expired: self.proof.handoff_expired.clone(),
            #[cfg(test)]
            forced_handoff_expiry: AtomicBool::new(false),
            context: Some((
                context.id.clone(),
                context.incarnation.clone(),
                context.generation,
            )),
        });
        let mut scoped = store.clone();
        scoped.workspace_check = Some(proof.clone());
        Ok(Self {
            store: scoped,
            proof,
            owns: true,
        })
    }
}

impl WorkspaceCheck {
    fn current(&self) -> Result<()> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(fenced("workspace_proof_released"));
        }
        #[cfg(test)]
        let handoff_now =
            crate::production_runtime::terminal_restart::handoff_test_control::handoff_clock(
                &self.conversation,
            )
            .unwrap_or_else(Instant::now);
        #[cfg(not(test))]
        let handoff_now = Instant::now();
        let expired = self
            .handoff_deadline()
            .is_some_and(|deadline| handoff_now >= deadline);
        #[cfg(test)]
        let expired = expired || self.forced_handoff_expiry.load(Ordering::SeqCst);
        if expired {
            self.handoff_expired.store(true, Ordering::SeqCst);
            return Err(fenced("workspace_handoff_expired"));
        }
        if let Some(installation) = &self.installation {
            because(installation.check_retained(), "workspace_retained_changed")?;
            let current = installation.retained_stamp()?;
            if Some(current) != self.retained {
                if self.retained.as_ref().is_some_and(|expected| {
                    expected
                        .iter()
                        .zip(&current)
                        .all(|(expected, current)| expected.same_authority_attributes(current))
                }) {
                    self.stamp_changed.store(true, Ordering::SeqCst);
                }
                return Err(fenced("workspace_stamp_changed"));
            }
        }
        Ok(())
    }
}

impl Store {
    pub(in crate::production_runtime) async fn check_workspace_before_writer(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        selected: Option<Arc<Installation>>,
    ) -> Result<WorkspacePreflight> {
        self.check_workspace_before_writer_until(
            owner,
            conversation,
            selected,
            Instant::now() + PHYSICAL_BUDGET,
        )
        .await
    }

    async fn check_workspace_before_writer_until(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        selected: Option<Arc<Installation>>,
        deadline: Instant,
    ) -> Result<WorkspacePreflight> {
        if let Some(proof) = &self.workspace_check {
            if &proof.owner != owner || &proof.conversation != conversation {
                return Err(fenced("workspace_scope"));
            }
            self.workspace_check_current()?;
            if proof.effect.load(Ordering::SeqCst) {
                return Err(fenced("workspace_effect_used"));
            }
            proof.lent.store(true, Ordering::SeqCst);
            return Ok(WorkspacePreflight {
                store: self.clone(),
                proof: proof.clone(),
                owns: false,
            });
        }
        // A running command may create an ordinary child file while Root is
        // checking the project. Discard that entire observation and permit one
        // complete fresh check, before any writer, outer connection or action.
        // Root refusals and already-issued/stale proofs never enter this path.
        for _ in 0..2 {
            if let Some(checked) = self
                .workspace_preflight_attempt(owner, conversation, selected.clone(), deadline)
                .await?
            {
                return Ok(checked);
            }
        }
        Err(fenced("workspace_changed_during_check"))
    }

    async fn workspace_preflight_attempt(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        selected: Option<Arc<Installation>>,
        deadline: Instant,
    ) -> Result<Option<WorkspacePreflight>> {
        if Instant::now() >= deadline {
            return Err(RuntimeStoreError::Unavailable);
        }
        #[cfg(test)]
        let legacy = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(version),0) FROM _sqlx_migrations WHERE success=1",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(db)?
            < 40;
        #[cfg(not(test))]
        let legacy = false;
        let row = if legacy {
            None
        } else {
            sqlx::query("SELECT id,generation,identity_json FROM workspace_projects WHERE owner_id=? AND conversation_id=?")
            .bind(owner.to_string()).bind(conversation.to_string()).fetch_optional(&self.pool).await.map_err(db)?
        };
        let project = row.map(|row| {
            (
                row.get::<String, _>("id"),
                row.get::<i64, _>("generation"),
                row.get::<String, _>("identity_json"),
            )
        });
        let installation = match selected {
            Some(selected) => Some(selected),
            None => project
                .as_ref()
                .map(|(id, _, _)| {
                    self.workspace_handles
                        .0
                        .lock()
                        .map_err(|_| RuntimeStoreError::Unavailable)?
                        .get(id)
                        .cloned()
                        .ok_or_else(|| fenced("workspace_unretained"))
                })
                .transpose()?,
        };
        let before = installation
            .as_ref()
            .map(|installation| installation.retained_stamp())
            .transpose()?;
        let evidence_at = Instant::now();
        if let Some(installation) = &installation {
            let retained = installation.clone();
            // No inherited Tokio Handle, or blocking-pool shutdown wait after
            // timeout. Root's read-only transport has its own bounded deadline;
            // a late result is discarded and can never produce a scoped proof.
            let (ready, response) = tokio::sync::oneshot::channel();
            let _reader = std::thread::Builder::new()
                .name("workspace-preflight".into())
                .spawn(move || {
                    let _ = ready.send(retained.check());
                })
                .map_err(|_| RuntimeStoreError::Unavailable)?;
            because(
                tokio::time::timeout_at(deadline.into(), response)
                    .await
                    .map_err(|_| RuntimeStoreError::Unavailable)?
                    .map_err(|_| RuntimeStoreError::Unavailable)?,
                "workspace_root_check",
            )?;
        }
        let retained = installation
            .as_ref()
            .map(|installation| installation.retained_stamp())
            .transpose()?;
        if before != retained {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err(RuntimeStoreError::Unavailable);
        }
        let proof = Arc::new(WorkspaceCheck {
            owner: owner.clone(),
            conversation: conversation.clone(),
            project,
            deadline: installation
                .as_ref()
                .filter(|i| i.root_attested())
                .map(|_| Instant::now() + HANDOFF),
            rearmed: Arc::new(OnceLock::new()),
            evidence_at,
            lent: AtomicBool::new(false),
            physical_deadline: deadline,
            installation,
            alive: AtomicBool::new(true),
            effect: Arc::new(AtomicBool::new(false)),
            stamp_changed: AtomicBool::new(false),
            handoff_expired: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            forced_handoff_expiry: AtomicBool::new(false),
            retained,
            context: self
                .authority
                .as_ref()
                .map(|c| (c.id.clone(), c.incarnation.clone(), c.generation)),
        });
        let mut store = self.clone();
        store.workspace_check = Some(proof.clone());
        Ok(Some(WorkspacePreflight {
            store,
            proof,
            owns: true,
        }))
    }

    pub(in crate::production_runtime) async fn check_binding_before_writer(
        &self,
        binding: &Binding,
    ) -> Result<WorkspacePreflight> {
        self.check_workspace_before_writer(&binding.owner_id, &binding.conversation_id, None)
            .await
    }

    /// Trusted local composition only. This read-only preflight grants no
    /// dispatch; every later Store fence still validates its original grant.
    /// Call before opening a Root control connection which will await a frame.
    pub async fn preflight_workspace(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<WorkspacePreflight> {
        self.check_workspace_before_writer(owner, conversation, None)
            .await
    }

    pub(in crate::production_runtime) fn check_workspace_installation(
        &self,
        installation: &Arc<Installation>,
    ) -> Result<()> {
        let Some(proof) = &self.workspace_check else {
            if installation.root_attested() {
                return Err(RuntimeStoreError::Unavailable);
            }
            return installation.check();
        };
        if !proof
            .installation
            .as_ref()
            .is_some_and(|expected| Arc::ptr_eq(expected, installation))
        {
            return Err(fenced("workspace_installation"));
        }
        self.workspace_check_current()
    }

    pub(in crate::production_runtime) fn checked_workspace_installation(
        &self,
        project: &str,
    ) -> Result<Arc<Installation>> {
        if let Some(proof) = &self.workspace_check {
            self.workspace_check_current()?;
            if proof
                .project
                .as_ref()
                .is_none_or(|(id, _, _)| id != project)
            {
                return Err(fenced("workspace_installation"));
            }
            // An explicit grant can retain different descriptors from a
            // reopened pool. Use the exact installation freshly verified for
            // this attempt; the writer still checks its full durable identity.
            return proof.installation.clone().ok_or(RuntimeStoreError::Fenced);
        }
        self.workspace_handles
            .0
            .lock()
            .map_err(|_| RuntimeStoreError::Unavailable)?
            .get(project)
            .cloned()
            .ok_or(RuntimeStoreError::Fenced)
    }

    pub(in crate::production_runtime) fn check_workspace_row(
        &self,
        binding: &Binding,
        project: Option<(&str, i64, &str)>,
    ) -> Result<()> {
        if let Some(proof) = &self.workspace_check {
            if proof.owner != binding.owner_id
                || proof.conversation != binding.conversation_id
                || proof
                    .project
                    .as_ref()
                    .map(|(id, generation, identity)| (id.as_str(), *generation, identity.as_str()))
                    != project
            {
                return Err(fenced("workspace_project_row"));
            }
            self.workspace_check_current()?;
        }
        Ok(())
    }

    pub(in crate::production_runtime) fn workspace_check_current(&self) -> Result<()> {
        if let Some(proof) = &self.workspace_check {
            if proof.context
                != self
                    .authority
                    .as_ref()
                    .map(|c| (c.id.clone(), c.incarnation.clone(), c.generation))
            {
                return Err(fenced("workspace_context"));
            }
            proof.current()?;
        }
        Ok(())
    }

    pub(in crate::production_runtime) fn workspace_effect_once(&self) -> Result<()> {
        self.workspace_check_current()?;
        if self
            .workspace_check
            .as_ref()
            .is_some_and(|proof| proof.effect.swap(true, Ordering::SeqCst))
        {
            return Err(fenced("workspace_effect_used"));
        }
        Ok(())
    }
}
