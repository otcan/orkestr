//! Exercise dispatcher wakes against a real window credential and Core store.
use super::*;
use crate::{
    beta_config::BetaConfig,
    window_runtime::{
        handles::{Generation, Handles},
        initial::InitialAuthority,
        manager_client::ManagerClient,
    },
};
use orkestr_v2_application::{runtime::*, IntakeStore};
use orkestr_v2_contracts::{
    ConversationId, ExecutionPhase, ExecutionWindowRequest, MessageInput, OwnerId,
};
use orkestr_v2_store_sqlite::Store;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

const BROWSER: &str = "synthetic-auto-accept-browser";

struct Fixture {
    root: std::path::PathBuf,
    store: Store,
    owner: OwnerId,
    home: ConversationId,
    bound: Store,
    generation: Generation,
    provider: ProviderAdmission,
}

async fn running() -> Fixture {
    let root = std::path::PathBuf::from(std::env::var_os("ORKESTR_V2_HOME").unwrap())
        .join(format!("auto-accept-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(&root.join("core.sqlite3")).await.unwrap();
    let home = store.setup("owner", "synthetic-hash").await.unwrap();
    let owner = store.credentials("owner").await.unwrap().unwrap().0;
    store.save_session(BROWSER, &owner).await.unwrap();
    let initial = store
        .bootstrap_execution_window_authenticated(
            BROWSER,
            &home,
            ProductionSupervisorConfig {
                provider: ProviderKind::Codex,
                namespace: "synthetic-auto-accept".into(),
                supervisor_key: "synthetic-deep".into(),
                takeover: ProductionTakeover::First,
            },
        )
        .await
        .unwrap();
    let receipt = store
        .admit(
            &owner,
            &home,
            &MessageInput {
                client_message_id: "input:1".into(),
                text: "synthetic input".into(),
            },
        )
        .await
        .unwrap()
        .receipt;
    let window = store
        .admit_execution_window_authenticated(
            BROWSER,
            &home,
            &ExecutionWindowRequest {
                request_key: "window:1".into(),
                input_message_id: receipt.message_id,
                input_event_id: receipt.event_id,
                input_request_key: "input:1".into(),
                expected_generation: 0,
                window_id: None,
                predecessor_window_id: None,
            },
        )
        .await
        .unwrap()
        .status;
    let cap = initial
        .store()
        .issue_execution_window_credential(
            initial.credential(),
            window.window_id,
            window.generation,
            "synthetic-boot",
            window.expires_at_ms,
            &"a".repeat(64),
        )
        .await
        .unwrap();
    let bound = initial
        .store()
        .bind_execution_window(initial.credential(), &cap)
        .await
        .unwrap();
    let binding = initial.binding();
    let metadata = bound.authorize_session_metadata(binding).await.unwrap();
    let binding = bound
        .confirm_metadata_session(
            metadata,
            NativeSessionConfirmation {
                session_id: binding.session_id.clone(),
                expected_generation: binding.generation,
                native_session_id: "synthetic-auto-accept-native".into(),
                protocol_version: "codex-rpc-1".into(),
                source_event_key: "ready:1".into(),
            },
        )
        .await
        .unwrap()
        .binding()
        .clone();
    bound
        .activate_execution_window(
            cap.credential(),
            window.window_id,
            window.generation,
            "synthetic-boot",
        )
        .await
        .unwrap();
    let claim = bound
        .claim_next(&owner, &home, &binding.session_id, Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    let admission = bound
        .admit_run(&claim, &binding.session_id, binding.generation, "run:1")
        .await
        .unwrap();
    let DispatchClaimResult::Reserved(reserved) = bound
        .claim_provider_dispatch(&admission, "reserve:1")
        .await
        .unwrap()
    else {
        panic!("fresh reservation required")
    };
    bound.consume_execution(&reserved).await.unwrap();
    let f = Fixture {
        root,
        store,
        owner,
        home,
        bound,
        generation: Generation {
            window: window.window_id,
            number: window.generation,
        },
        provider: admission.provider,
    };
    f.observe(1, ProviderEvent::Started).await;
    f
}

impl Fixture {
    async fn observe(&self, sequence: u64, event: ProviderEvent) {
        let p = &self.provider;
        self.bound
            .append_provider_event(
                &self.owner,
                p,
                &ProviderEventInput {
                    run_id: p.run.run_id.clone(),
                    session_id: p.run.session_id.clone(),
                    lease_generation: p.run.lease_generation,
                    dispatch_fence: p.run.dispatch_fence,
                    sequence,
                    event,
                },
            )
            .await
            .unwrap();
    }

    async fn local_controller(&self) -> Controller {
        let controller = self.controller();
        let entry = controller.existing(&self.home).unwrap();
        entry.model_starting_task().await;
        entry
            .handles()
            .install(
                self.generation,
                crate::execution_registry::ExecutionScope {
                    store: self.bound.clone(),
                    control: Some(crate::control_registry::ControlRegistry::new(
                        self.owner.clone(),
                        self.home.clone(),
                    )),
                    tasks: None,
                },
            )
            .unwrap();
        controller
    }

    async fn propose(&self) {
        self.observe(2, ProviderEvent::CompletedProposal { synthetic: false })
            .await;
    }

    fn controller(&self) -> Controller {
        let config: BetaConfig = serde_json::from_value(serde_json::json!({
            "schema_version":1,"owner_id":self.owner,"conversation_id":self.home,
            "manager_socket":self.root.join("absent-manager.sock"),"launcher":"/opt/synthetic/launcher",
            "launcher_sha256":"a".repeat(64),"workspace":"/srv/synthetic/workspace",
            "namespace":"synthetic-native","supervisor_key":"synthetic-supervisor"
        }))
        .unwrap();
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        let parent = stat.rsplit_once(')').unwrap().1.split_whitespace().nth(1);
        let manager = ManagerClient::new(
            config.manager_socket.clone(),
            self.owner.clone(),
            self.home.clone(),
            parent.unwrap().parse().unwrap(),
        )
        .unwrap();
        Controller::new(
            config.clone(),
            self.root.clone(),
            self.store.clone(),
            Arc::new(InitialAuthority::new(&config).unwrap()),
            Handles::new(self.owner.clone(), self.home.clone()).unwrap(),
            manager,
        )
        .unwrap()
    }
    async fn phase(&self) -> ExecutionPhase {
        self.store
            .execution_status(&self.owner, &self.home)
            .await
            .unwrap()
            .unwrap()
            .phase
    }
    async fn finish(self) {
        self.store.close().await;
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

#[tokio::test]
async fn without_a_live_local_window_nothing_is_accepted() {
    let f = running().await;
    f.propose().await;
    let controller = f.controller();
    assert_eq!(f.phase().await, ExecutionPhase::AwaitingAcceptance);
    assert_eq!(controller.auto_accept_once().await.unwrap(), 0);
    // A remembered owner session grants the pass nothing either.
    controller.remember_authenticated(BROWSER).await;
    assert_eq!(controller.auto_accept_once().await.unwrap(), 0);
    assert_eq!(f.phase().await, ExecutionPhase::AwaitingAcceptance);
    f.finish().await;
}

#[tokio::test]
async fn proposal_commit_wakes_auto_accept_before_the_sweep() {
    let f = running().await;
    let controller = f.local_controller().await;
    let mut wake = AutoAcceptWake::new(f.store.changes().subscribe_acceptance());
    assert!(!wake.next(None).await, "initial sweep");
    assert_eq!(controller.auto_accept_once().await.unwrap(), 0);

    f.propose().await;
    tokio::time::pause();
    let observed = wake.next(None).await;
    assert!(
        observed,
        "proposal must wake the dispatcher before its next sweep"
    );
    tokio::time::resume();
    assert_eq!(controller.auto_accept_once().await.unwrap(), 1);
    assert_eq!(f.phase().await, ExecutionPhase::Completed);
    f.finish().await;
}

#[tokio::test]
async fn provider_progress_does_not_wake_acceptance() {
    let f = running().await;
    let receiver = f.store.changes().subscribe_acceptance();
    f.observe(2, ProviderEvent::Progress("synthetic progress".into()))
        .await;
    assert!(!receiver.has_changed().unwrap());
    f.finish().await;
}

#[tokio::test]
async fn sweep_recovers_an_acceptable_proposal_without_a_notification() {
    let f = running().await;
    let controller = f.local_controller().await;
    // The test receiver is deliberately disconnected from the store's hooks.
    let (_missed, changes) = watch::channel(());
    let mut wake = AutoAcceptWake::new(changes);
    assert!(!wake.next(None).await, "initial sweep");
    assert_eq!(controller.auto_accept_once().await.unwrap(), 0);

    f.propose().await;
    tokio::time::pause();
    wake.sweep.reset();
    let start = time::Instant::now();
    assert!(!wake.next(None).await);
    assert!((SWEEP..=SWEEP + Duration::from_millis(1)).contains(&start.elapsed()));
    tokio::time::resume();
    assert_eq!(controller.auto_accept_once().await.unwrap(), 1);
    assert_eq!(f.phase().await, ExecutionPhase::Completed);
    f.finish().await;
}
