//! ORK-878: a Stop the system makes (runtime shutdown, work deadline, budget,
//! release train, operator deploy cut) must not silently revoke the chat's
//! durable timers. The owner's Stop still holds them until the owner enables
//! them again. Real Store transactions; every Stop boundary comes from the
//! path that issues it in production.
use super::*;
use crate::history_import::timers::{
    authority::DurableTimerEnable, input::SystemStopCrossing, TimerControl, TimerControlRequest,
    TimerEnableRequest, TimerImportRequest, TimerSchedule, TimerTarget,
};
use crate::history_import::HistoryError;
use orkestr_v2_contracts::ExecutionControlRequest;

/// The timer service's own machine session, separate from the window's.
fn timer_service() -> String {
    "cd".repeat(32)
}

#[derive(Clone, Copy, Debug)]
enum Cut {
    /// A server runtime Stop as recorded until 2026-12-05 (unguarded
    /// `request_cancel_for`, bare key). The KDP boundary is one of these.
    Runtime(&'static str),
    /// A server runtime Stop today: `request_platform_cancel`, then the stopped
    /// window retires and records its boundary under `platform/`.
    Platform(&'static str),
    /// The guarded public Stop route: the owner's web UI, and the release
    /// train or an operator acting with the owner's session.
    Public(&'static str),
    /// The public route with `stop_origin: release_train`.
    ReleaseTrain(&'static str),
}

const OWNER_UI_KEY: &str = "6f9619ff-8b86-4011-b42d-00c04fc964ff";

/// Every Stop family that writes a Deep Stop boundary without the owner.
/// Fast and Worker Stops never write one (`cancellation.rs`, Deep only).
const SYSTEM: [Cut; 8] = [
    Cut::Runtime("isolated-runtime-shutdown"),
    Cut::Runtime("execution-window-work-deadline"),
    Cut::Runtime("execution-run-budget-expired"),
    Cut::Platform("isolated-runtime-shutdown"),
    Cut::Public("release-0123456789ab-6f9619ff-8b86-4011-b42d-00c04fc964ff"),
    Cut::Public("forced-release-20261111-synthetic"),
    Cut::Public("lead:force-deploy-stop:5"),
    Cut::ReleaseTrain("release-0123456789ab-synthetic"),
];

async fn enable(w: &Window, key: &str, expected_revision: i64) -> Uuid {
    let namespace = Uuid::new_v4();
    w.f.store
        .import_dormant_timer_for(
            &w.browser_credential,
            &w.f.owner,
            &TimerImportRequest {
                namespace,
                source_namespace: "synthetic-v1".into(),
                source_timer_id: format!("timer-{key}"),
                source_enabled: true,
                schedule: TimerSchedule::Interval { every_ms: 60_000 },
            },
            &TimerTarget {
                conversation_id: w.f.conversation.clone(),
                label: "Synthetic daily check".into(),
                source_thread_id: "synthetic-thread".into(),
            },
        )
        .await
        .unwrap();
    grant(w, namespace, key, expected_revision).await;
    namespace
}

async fn grant(w: &Window, namespace: Uuid, key: &str, expected_revision: i64) {
    w.f.store
        .enable_durable_timer(
            &w.browser_credential,
            &w.f.owner,
            &DurableTimerEnable {
                timer: TimerEnableRequest {
                    namespace,
                    expected_revision,
                    request_key: format!("enable-{key}"),
                    conversation_id: w.f.conversation.clone(),
                },
                instruction: "Synthetic scheduled task".into(),
            },
        )
        .await
        .unwrap();
}

async fn due(w: &Window, namespace: Uuid) {
    sqlx::query("UPDATE dormant_timers SET next_due_ms=CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)-1 WHERE namespace=?")
        .bind(namespace.to_string())
        .execute(&w.f.store.pool)
        .await
        .unwrap();
}

async fn fire(
    scheduler: &Store,
    namespace: Uuid,
) -> crate::history_import::Result<crate::history_import::timers::input::TimerInputReceipt> {
    let issuer = scheduler
        .authorize_timer_scheduler(namespace)
        .await
        .unwrap();
    scheduler
        .admit_authorized_timer_turn(&issuer, namespace, true)
        .await
}

async fn inputs(w: &Window, namespace: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM dormant_timer_inputs WHERE namespace=?")
        .bind(namespace.to_string())
        .fetch_one(&w.f.store.pool)
        .await
        .unwrap()
}

async fn armed(w: &Window, namespace: Uuid) -> bool {
    w.f.store
        .dormant_timer_detail(&w.browser_credential, &w.f.owner, namespace)
        .await
        .unwrap()
        .durable_authority
}

/// Stops the running writer as `cut` does and retires its window. Returns the
/// boundary's event sequence, after checking the provenance it recorded.
async fn stop(w: &Window, writing: &ConsumedProviderDispatch, cut: Cut) -> i64 {
    let p = writing.provider();
    let run = &p.run.run_id;
    let cancel = match cut {
        Cut::Runtime(key) => w.bound.request_cancel(&w.f.owner, run, key).await.unwrap(),
        Cut::Platform(key) => w
            .bound
            .request_platform_cancel(&w.f.owner, run, key)
            .await
            .unwrap(),
        Cut::Public(key) | Cut::ReleaseTrain(key) => {
            let status = w
                .bound
                .execution_run_status_authenticated(&w.browser_credential, &w.f.conversation, run)
                .await
                .unwrap()
                .unwrap();
            let request = ExecutionControlRequest {
                run_id: run.clone(),
                expected_revision: status.revision,
                expected_control_revision: status.control_revision,
                request_key: key.into(),
            };
            let (credential, conversation) = (&w.browser_credential, &w.f.conversation);
            let stopped = if matches!(cut, Cut::ReleaseTrain(_)) {
                w.bound
                    .stop_execution_for_release_train_authenticated(
                        credential,
                        conversation,
                        &request,
                    )
                    .await
            } else {
                w.bound
                    .stop_execution_control_authenticated_holding(
                        credential,
                        conversation,
                        &request,
                        true,
                    )
                    .await
            };
            stopped.unwrap().1
        }
    };
    let mut stopped = p.clone();
    stopped.run = cancel.new_fenced_admission;
    w.bound
        .append_provider_event(
            &w.f.owner,
            &stopped,
            &observation(&stopped, 2, ProviderEvent::Stopped),
        )
        .await
        .unwrap();
    let (credential, window) = (w.credential.credential(), w.status.window_id);
    w.bound
        .begin_execution_window_retirement(credential, window, 1, "role-test-boot")
        .await
        .unwrap();
    w.bound
        .retire_terminal_supervisor(credential, run)
        .await
        .unwrap();
    w.bound
        .retire_execution_window(credential, window, 1, "role-test-boot", run)
        .await
        .unwrap();
    let (key, guarded, sequence): (String, bool, i64) = sqlx::query_as("SELECT c.request_key,c.request_revision IS NOT NULL,e.sequence FROM production_stop_boundaries b JOIN production_cancellations c ON c.event_id=b.event_id JOIN events e ON e.id=b.event_id WHERE b.run_id=?")
        .bind(run.to_string())
        .fetch_one(&w.f.store.pool)
        .await
        .unwrap();
    let recorded = match cut {
        Cut::Runtime(key) | Cut::Public(key) => (key.to_owned(), matches!(cut, Cut::Public(_))),
        Cut::Platform(key) => (format!("platform/{key}"), false),
        Cut::ReleaseTrain(key) => (format!("release_train/{key}"), true),
    };
    assert_eq!((key, guarded), recorded, "{cut:?}");
    sequence
}

/// A timer fires once, the writer is stopped, then the timer is due again.
async fn stopped_while_enabled(cut: Cut) -> (Window, Store, Uuid, i64) {
    let w = Window::open().await;
    w.activate().await;
    let namespace = enable(&w, "daily-check", 1).await;
    let writing = writer(&w, "timer-stop-writer").await;
    let p = writing.provider();
    w.bound
        .append_provider_event(&w.f.owner, p, &observation(p, 1, ProviderEvent::Started))
        .await
        .unwrap();
    w.f.store
        .save_session(&timer_service(), &w.f.owner)
        .await
        .unwrap();
    let scheduler =
        w.f.store
            .authorize_timer_supervisor(&timer_service())
            .await
            .unwrap();
    due(&w, namespace).await;
    let before = fire(&scheduler, namespace).await.unwrap();
    assert_eq!(before.system_stop_crossing, None);
    let boundary = stop(&w, &writing, cut).await;
    due(&w, namespace).await;
    (w, scheduler, namespace, boundary)
}

/// Each system Stop family on its own: the timer still reads armed and its
/// next occurrence fires once, reporting the Stop it crossed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_system_stop_family_keeps_durable_timers_firing() {
    let mut revoked = Vec::new();
    for cut in SYSTEM {
        let (w, scheduler, namespace, boundary) = stopped_while_enabled(cut).await;
        let still_armed = armed(&w, namespace).await;
        let fired = fire(&scheduler, namespace).await;
        let reported = fired.as_ref().ok().and_then(|r| r.system_stop_crossing);
        if !still_armed
            || reported
                != Some(SystemStopCrossing {
                    enable_cut: 0,
                    boundaries: 1,
                    last_boundary_sequence: boundary,
                })
            || inputs(&w, namespace).await != 2
        {
            revoked.push(format!(
                "{cut:?}: armed={still_armed} fired={:?}",
                fired.err()
            ));
        }
    }
    assert!(
        revoked.is_empty(),
        "system Stops revoked timers: {revoked:#?}"
    );
}

/// The exact KDP Stop and today's runtime Stop: no double fire across a
/// replay or a restart, and the crossing is reported only once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_system_stop_fires_once_across_replay_and_restart() {
    for cut in [
        Cut::Runtime("isolated-runtime-shutdown"),
        Cut::Platform("isolated-runtime-shutdown"),
    ] {
        let (w, scheduler, namespace, boundary) = stopped_while_enabled(cut).await;
        assert!(armed(&w, namespace).await, "{cut:?}");
        let after = fire(&scheduler, namespace).await.unwrap();
        assert!(!after.duplicate, "{cut:?}");
        assert_eq!(
            after.system_stop_crossing,
            Some(SystemStopCrossing {
                enable_cut: 0,
                boundaries: 1,
                last_boundary_sequence: boundary,
            }),
            "{cut:?}"
        );
        assert_eq!(inputs(&w, namespace).await, 2, "{cut:?}");

        // No double fire: the occurrence is spent until the schedule is due again.
        assert!(
            matches!(
                fire(&scheduler, namespace).await,
                Err(HistoryError::Conflict)
            ),
            "{cut:?}"
        );
        assert!(scheduler
            .due_timer_scheduler_candidates(None, 32)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(inputs(&w, namespace).await, 2, "{cut:?}");

        // A restart (new process, new scheduler lease) fires nothing extra, and
        // the next occurrence neither re-reports the Stop nor needs a re-enable.
        scheduler.retire_timer_supervisor().await.unwrap();
        let process = Store::open(&w.f.root.join("core.sqlite3")).await.unwrap();
        let restarted = process
            .authorize_timer_supervisor(&timer_service())
            .await
            .unwrap();
        assert!(restarted
            .due_timer_scheduler_candidates(None, 32)
            .await
            .unwrap()
            .is_empty());
        assert!(
            matches!(
                fire(&restarted, namespace).await,
                Err(HistoryError::Conflict)
            ),
            "{cut:?}"
        );
        assert_eq!(inputs(&w, namespace).await, 2, "{cut:?}");
        due(&w, namespace).await;
        let next = fire(&restarted, namespace).await.unwrap();
        assert!(!next.duplicate, "{cut:?}");
        assert_eq!(next.system_stop_crossing, None, "{cut:?}");
        assert_eq!(next.claim.generation, after.claim.generation, "{cut:?}");
        assert_eq!(inputs(&w, namespace).await, 3, "{cut:?}");
        assert!(armed(&w, namespace).await, "{cut:?}");
        process.close().await;
    }
}

/// The owner's web UI Stop, and a public Stop whose key reads like a runtime
/// key or is an unknown client's: all hold until the owner enables again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_stop_still_holds_durable_timers_until_the_owner_enables_them() {
    for cut in [
        Cut::Public(OWNER_UI_KEY),
        Cut::Public("isolated-runtime-shutdown"),
        Cut::Public("6F9619FF-8B86-4011-B42D-00C04FC964FF"),
    ] {
        let (w, scheduler, namespace, boundary) = stopped_while_enabled(cut).await;
        assert!(!armed(&w, namespace).await, "{cut:?}");
        for _ in 0..2 {
            assert!(
                matches!(
                    fire(&scheduler, namespace).await,
                    Err(HistoryError::Conflict)
                ),
                "{cut:?}"
            );
        }
        assert_eq!(inputs(&w, namespace).await, 1, "{cut:?}");

        // Only the owner's disable and fresh enable arm it again.
        let current =
            w.f.store
                .dormant_timer_receipt(&w.browser_credential, &w.f.owner, namespace)
                .await
                .unwrap();
        let disabled =
            w.f.store
                .control_dormant_timer(
                    &w.browser_credential,
                    &w.f.owner,
                    &TimerControlRequest {
                        namespace,
                        expected_revision: current.revision,
                        request_key: "disable-after-stop".into(),
                        action: TimerControl::Disable,
                    },
                )
                .await
                .unwrap();
        grant(&w, namespace, "after-stop", disabled.revision).await;
        assert!(armed(&w, namespace).await, "{cut:?}");
        due(&w, namespace).await;
        let rearmed = fire(&scheduler, namespace).await.unwrap();
        assert_eq!(rearmed.system_stop_crossing, None, "{cut:?}");
        assert!(rearmed.claim.generation > 1, "{cut:?}");
        let cut_sequence: i64 = sqlx::query_scalar(
            "SELECT stop_sequence FROM dormant_timer_input_guards WHERE namespace=? AND generation=?",
        )
        .bind(namespace.to_string())
        .bind(rearmed.claim.generation)
        .fetch_one(&w.f.store.pool)
        .await
        .unwrap();
        assert_eq!(cut_sequence, boundary, "{cut:?}");
        assert_eq!(inputs(&w, namespace).await, 2, "{cut:?}");
    }
}
