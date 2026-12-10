//! A separate project command sandbox; native provider policy stays read-only.
//! The optional trusted profile adds host toolchains, optional network,
//! explicit credential allowlists and detached jobs, all operator-configured.
mod command;
mod jobs;
mod managed;
mod operation;
mod render;

use crate::delegated_process::RESULT_MARGIN_MS;
use jobs::{Jobs, Started};
use operation::{Control, Operation};
use orkestr_runtime::workspace_exec::{profile::TrustedProfile, CommandKind, WorkspaceExecSandbox};
use orkestr_v2_store_sqlite::{
    ConsumedWorkspaceExec, Store, WorkspaceExecConsumption, WorkspaceExecDelegation,
    WorkspaceExecOutput, WorkspaceExecProfile, WorkspaceExecResultPreparation,
    WorkspaceExecResultReservation,
};
use std::{
    path::Path,
    sync::{Arc, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;

const QUEUE_DEADLINE: Duration = Duration::from_millis(200);
const MAX_JOB_WAIT: Duration = Duration::from_secs(20);
static GATES: OnceLock<(Arc<Semaphore>, Arc<Semaphore>)> = OnceLock::new();

pub(crate) struct WorkspaceExecDispatcher {
    store: Store,
    credential: Arc<str>,
    profile: Arc<WorkspaceExecProfile>,
    sandbox: Option<Arc<WorkspaceExecSandbox>>,
    managed: Option<managed::Managed>,
    jobs: Option<Arc<Jobs>>,
    worker_run_ms: Option<u32>,
}

impl WorkspaceExecDispatcher {
    pub(crate) fn configured(
        store: Store,
        credential: String,
        profile: Arc<WorkspaceExecProfile>,
        cgroup_root: &Path,
        toolchain_root: &Path,
        trusted: Option<(TrustedProfile, &Path)>,
    ) -> Result<Self, &'static str> {
        let (sandbox, jobs) = match trusted {
            Some((trusted, jobs_directory)) => {
                let jobs = (trusted.max_jobs > 0)
                    .then(|| Jobs::for_directory(jobs_directory))
                    .transpose()?;
                let sandbox =
                    WorkspaceExecSandbox::configured_trusted(cgroup_root, toolchain_root, trusted);
                (sandbox, jobs)
            }
            None => (
                WorkspaceExecSandbox::configured(cgroup_root, toolchain_root),
                None,
            ),
        };
        Ok(Self {
            store,
            credential: credential.into(),
            profile,
            sandbox: Some(Arc::new(
                sandbox.map_err(|_| "workspace command sandbox unavailable")?,
            )),
            managed: None,
            jobs,
            worker_run_ms: None,
        })
    }

    /// Trusted Worker run budget; only meaningful with the trusted profile.
    pub(crate) fn with_worker_run_ms(mut self, worker_run_ms: Option<u32>) -> Self {
        self.worker_run_ms = worker_run_ms.filter(|_| self.trusted());
        self
    }

    pub(crate) fn worker_run_ms(&self) -> Option<u32> {
        self.worker_run_ms
    }

    pub(crate) fn profile(&self) -> &Arc<WorkspaceExecProfile> {
        &self.profile
    }

    pub(crate) fn trusted(&self) -> bool {
        self.managed.is_some()
            || self
                .sandbox
                .as_ref()
                .is_some_and(|sandbox| sandbox.trusted().is_some())
    }

    /// Queue/authority failures never cause a replacement grant or command retry.
    /// Retained resources survive async cancellation until physical cleanup.
    pub(crate) async fn run_native(
        &self,
        delegation: WorkspaceExecDelegation,
        retained: Box<dyn Send + 'static>,
    ) -> Result<WorkspaceExecResultReservation, &'static str> {
        let (total, active) =
            GATES.get_or_init(|| (Arc::new(Semaphore::new(12)), Arc::new(Semaphore::new(4))));
        let _total = total
            .clone()
            .try_acquire_owned()
            .map_err(|_| "workspace command queue full")?;
        let permit = tokio::time::timeout(QUEUE_DEADLINE, active.clone().acquire_owned())
            .await
            .map_err(|_| "workspace command queue expired")?
            .map_err(|_| "workspace command queue unavailable")?;
        command::check_admission(
            delegation.expires_at_ms(),
            self.managed.is_some(),
            self.trusted(),
        )?;
        let launch = match self
            .store
            .consume_workspace_exec(&self.credential, delegation)
            .await
            .map_err(|_| "workspace command consume refused")?
        {
            WorkspaceExecConsumption::Launch(launch) => Arc::new(launch),
            WorkspaceExecConsumption::ReconciliationRequired => {
                return Err("workspace command consume uncertain")
            }
        };
        // The restricted profile never interprets source text; the trusted one
        // reads its operation back from Core's consumed, audited source only.
        let operation = if self.trusted() {
            Operation::parse(launch.source()).ok_or("workspace job operation refused")?
        } else {
            Operation::Command(launch.source())
        };
        let output = match operation {
            Operation::Command(_) => match &self.managed {
                Some(managed) => {
                    self.managed_command(managed, launch.clone(), permit, retained, None)
                        .await?
                }
                None => self.command(&launch, permit, retained).await?,
            },
            Operation::Start(command) => {
                let command = command.to_owned();
                match &self.managed {
                    Some(managed) => {
                        self.managed_command(
                            managed,
                            launch.clone(),
                            permit,
                            retained,
                            Some(command),
                        )
                        .await?
                    }
                    None => self.start_job(&launch, command, (permit, retained)).await?,
                }
            }
            Operation::Status(id) => {
                self.control_job(&launch, id, Control::Status, (permit, retained))
                    .await?
            }
            Operation::Wait(id) => {
                self.control_job(&launch, id, Control::Wait, (permit, retained))
                    .await?
            }
            Operation::Cancel(id) => {
                self.control_job(&launch, id, Control::Cancel, (permit, retained))
                    .await?
            }
        };
        match self
            .store
            .prepare_workspace_exec_result(&self.credential, &launch, &output)
            .await
            .map_err(|_| "workspace command result refused")?
        {
            WorkspaceExecResultPreparation::Reserved(value) => Ok(value),
            WorkspaceExecResultPreparation::ReconciliationRequired => {
                Err("workspace command result uncertain")
            }
        }
    }

    async fn authorized(&self, launch: &ConsumedWorkspaceExec) -> bool {
        let result = tokio::time::timeout(
            if self.managed.is_some() {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(50)
            },
            self.store.check_workspace_exec(&self.credential, launch),
        )
        .await;
        matches!(result, Ok(Ok(())))
    }

    async fn start_job(
        &self,
        launch: &Arc<ConsumedWorkspaceExec>,
        command: String,
        retained: impl Send + 'static,
    ) -> Result<WorkspaceExecOutput, &'static str> {
        let jobs = self.jobs.clone().ok_or("background jobs are not enabled")?;
        let (store, credential, sandbox, cap) = (
            self.store.clone(),
            self.credential.clone(),
            self.sandbox
                .clone()
                .ok_or("legacy workspace sandbox absent")?,
            launch.clone(),
        );
        let timeout = sandbox.limits(CommandKind::Job).map(|l| l.timeout);
        let started = tokio::task::spawn_blocking(move || {
            let _retained = retained;
            store
                .with_workspace_exec_fence(&credential, &cap, |workspace| {
                    jobs.start(&sandbox, &command, workspace)
                })
                .map_err(|_| "workspace job fence refused")?
        })
        .await
        .map_err(|_| "workspace job join refused")??;
        if let (Started::Started(_), Some(jobs)) = (&started, &self.jobs) {
            jobs.monitor(
                self.store.clone(),
                self.credential.clone(),
                self.profile.clone(),
            );
        }
        Ok(render::started(&started, timeout.unwrap_or_default()))
    }

    async fn control_job(
        &self,
        launch: &Arc<ConsumedWorkspaceExec>,
        id: uuid::Uuid,
        control: Control,
        retained: impl Send + 'static,
    ) -> Result<WorkspaceExecOutput, &'static str> {
        let jobs = self.jobs.clone().ok_or("background jobs are not enabled")?;
        // Spend the one-use fence with no process: authority is current and the
        // control operation itself is what Core delivers exactly once.
        let (store, credential, cap) =
            (self.store.clone(), self.credential.clone(), launch.clone());
        tokio::task::spawn_blocking(move || {
            let _retained = retained;
            store
                .with_workspace_exec_fence(&credential, &cap, |_| Ok::<(), ()>(()))
                .map_err(|_| "workspace job fence refused")?
                .map_err(|_| "workspace job fence refused")
        })
        .await
        .map_err(|_| "workspace job join refused")??;
        match control {
            Control::Cancel => {
                let cancelled = jobs.cancel(id);
                if cancelled {
                    self.wait_finished(launch, &jobs, id, Duration::from_secs(5))
                        .await?;
                }
            }
            Control::Wait => {
                let remaining = launch.expires_at_ms() - now_ms()? - RESULT_MARGIN_MS;
                let wait = Duration::from_millis(remaining.max(0) as u64).min(MAX_JOB_WAIT);
                self.wait_finished(launch, &jobs, id, wait).await?;
            }
            Control::Status => {}
        }
        Ok(render::status(id, jobs.snapshot(id)))
    }

    async fn wait_finished(
        &self,
        launch: &ConsumedWorkspaceExec,
        jobs: &Jobs,
        id: uuid::Uuid,
        wait: Duration,
    ) -> Result<(), &'static str> {
        let until = Instant::now() + wait;
        while Instant::now() < until
            && jobs
                .snapshot(id)
                .is_some_and(|record| record.state == jobs::JobState::Running)
        {
            if !self.authorized(launch).await {
                return Err("workspace command authority changed");
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }
}

fn now_ms() -> Result<i64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .ok_or("workspace command clock refused")
}
