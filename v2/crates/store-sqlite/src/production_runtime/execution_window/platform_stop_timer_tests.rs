//! ORK-878: a Stop the system makes (runtime shutdown, work deadline, budget,
//! release train) must not silently revoke the chat's durable timers. The
//! owner's Stop still holds them until the owner enables them again. Real
//! Store transactions; every Stop boundary comes from its production path.
use super::*;
use crate::history_import::timers::{
    authority::DurableTimerEnable, input::SystemStopCrossing, TimerControl, TimerControlRequest,
    TimerEnableRequest, TimerImportRequest, TimerSchedule, TimerTarget,
};
use crate::history_import::HistoryError;

/// The timer service's own machine session, separate from the window's.
fn timer_service() -> String {
    "cd".repeat(32)
}

#[derive(Clone, Copy, Debug)]
enum Cut {
    /// A runtime shutdown: `request_platform_cancel`, then the stopped window
    /// retires and records its boundary under a `platform/` key.
    Platform,
    /// The owner's canonical Deep Stop.
    Owner,
    /// An owner Stop whose key reads like a system one. Every boundary
    /// recorded before Core wrote Stop provenance looks like this too.
    OwnerWithSystemLikeKey,
}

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
        Cut::Platform => {
            w.bound
                .request_platform_cancel(&w.f.owner, run, "isolated-runtime-shutdown")
                .await
        }
        Cut::Owner => w.bound.request_cancel(&w.f.owner, run, "owner-stop").await,
        Cut::OwnerWithSystemLikeKey => {
            w.bound
                .request_cancel(&w.f.owner, run, "isolated-runtime-shutdown")
                .await
        }
    }
    .unwrap();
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
    let (key, sequence): (String, i64) = sqlx::query_as("SELECT c.request_key,e.sequence FROM production_stop_boundaries b JOIN production_cancellations c ON c.event_id=b.event_id JOIN events e ON e.id=b.event_id WHERE b.run_id=?")
        .bind(run.to_string())
        .fetch_one(&w.f.store.pool)
        .await
        .unwrap();
    let recorded = match cut {
        Cut::Platform => "platform/isolated-runtime-shutdown",
        Cut::Owner => "owner-stop",
        Cut::OwnerWithSystemLikeKey => "isolated-runtime-shutdown",
    };
    assert_eq!(key, recorded, "{cut:?}");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_platform_stop_keeps_durable_timers_firing_and_reports_it_once() {
    let (w, scheduler, namespace, boundary) = stopped_while_enabled(Cut::Platform).await;
    assert!(armed(&w, namespace).await, "the timer still reads armed");
    let after = fire(&scheduler, namespace).await.unwrap();
    assert!(!after.duplicate);
    assert_eq!(
        after.system_stop_crossing,
        Some(SystemStopCrossing {
            enable_cut: 0,
            boundaries: 1,
            last_boundary_sequence: boundary,
        })
    );
    assert_eq!(inputs(&w, namespace).await, 2);

    // No double fire: the occurrence is spent until the schedule is due again.
    assert!(matches!(
        fire(&scheduler, namespace).await,
        Err(HistoryError::Conflict)
    ));
    assert!(scheduler
        .due_timer_scheduler_candidates(None, 32)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(inputs(&w, namespace).await, 2);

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
    assert!(matches!(
        fire(&restarted, namespace).await,
        Err(HistoryError::Conflict)
    ));
    assert_eq!(inputs(&w, namespace).await, 2);
    due(&w, namespace).await;
    let next = fire(&restarted, namespace).await.unwrap();
    assert!(!next.duplicate);
    assert_eq!(next.system_stop_crossing, None);
    assert_eq!(next.claim.generation, after.claim.generation);
    assert_eq!(inputs(&w, namespace).await, 3);
    assert!(armed(&w, namespace).await);
    process.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_stop_still_holds_durable_timers_until_the_owner_enables_them() {
    for cut in [Cut::Owner, Cut::OwnerWithSystemLikeKey] {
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
