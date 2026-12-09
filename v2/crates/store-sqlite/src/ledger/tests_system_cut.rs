//! A task ledger system continuation (ORK-896) held by the release train's
//! Hold-mode Stop boundary (ORK-902). It has no sender who could send it
//! again, so the release of the accepted cut's holds carries it like a timer
//! occurrence: after the cut turn's resume, once, in queue order, and a
//! `ledger-window:` intent the dispatcher withdrew goes back in line under
//! its own key. Its ledger continuation stays `queued` meanwhile. An owner or
//! operator Stop keeps holding it.
use super::tests_continue_control::continuation;
use super::tests_fixture::*;
use super::tests_rebind::{dispatch, inspect, queued, runs_of, withdraw};
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use crate::{CutPassRule, CutReleasePass};
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::InputAuthor;
use std::collections::HashSet;

const HOUR: i64 = 3_600_000;
/// The release train's Stop key for the running turn (`release-<head>-<run>`).
const RELEASE: &str = "release-0123456789ab-{run}";
const SYSTEM_TEXT: &str = "[Automatic continuation by the system, not an owner message]";
const TIMER_NOTE: &str = "[Held during an Orkestr update: this scheduled task was due";
const MESSAGE_NOTE: &str = "[Held during an Orkestr update: the message(s) below";

/// One pass over every candidate cut.
async fn release_all(lab: &Lab, wait_for_resume: bool) -> Vec<CutReleasePass> {
    let rule = CutPassRule {
        wait_for_resume,
        pass_blockers: false,
    };
    let store = lab.store();
    let mut passes = Vec::new();
    for cut in store
        .cut_release_candidates(None, now_ms() + 60_000, 50)
        .await
        .unwrap()
    {
        passes.push(
            store
                .release_cut_holds(&cut.boundary_event_id, rule, &HashSet::new(), 50)
                .await
                .unwrap(),
        );
    }
    passes
}

fn released(passes: &[CutReleasePass]) -> Vec<(String, bool)> {
    passes
        .iter()
        .flat_map(|p| p.released.iter())
        .map(|h| (h.message_id.clone(), h.restored_intent))
        .collect()
}

async fn held_rows(lab: &Lab, message: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM production_held_inputs WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

/// A due wait of a fresh task, admitted by the timer supervisor behind the
/// running turn: the `ledger-system:` input with its queued `ledger-window:`
/// intent.
async fn system_input(lab: &Lab) -> (LedgerTaskId, Uuid) {
    let task = lab.task("report").await;
    lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    sqlx::query("UPDATE ledger_system_continuations SET due_ms=1 WHERE state='scheduled'")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(sup.advance_ledger_system(true).await.unwrap().admitted, 1);
    sup.retire_timer_supervisor().await.unwrap();
    let message: String = sqlx::query_scalar(
        "SELECT message_id FROM ledger_system_continuations WHERE state='admitted'",
    )
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    let message = Uuid::parse_str(&message).unwrap();
    let (key, state) = queued(lab, message).await;
    assert!(key.starts_with("ledger-window:"), "{key}");
    assert_eq!(state, "queued");
    (task, message)
}

/// The system input, held by `key`'s Hold-mode Stop of the running turn.
async fn held_by(key: &str) -> (Lab, LedgerTaskId, Uuid) {
    let lab = Lab::new().await;
    let (task, message) = system_input(&lab).await;
    let key = key.replace("{run}", &lab.run.to_string());
    lab.case.stop_turn(&lab.c, &key, Cut::Guarded).await;
    assert_eq!(held_rows(&lab, message).await, 1);
    assert_eq!(inspect(&lab, message).await, Err(RuntimeStoreError::Fenced));
    (lab, task, message)
}

#[tokio::test]
async fn a_withdrawn_held_system_continuation_is_restored_once_across_restarts() {
    let (mut lab, task, message) = held_by(RELEASE).await;
    let (key, _) = queued(&lab, message).await;
    // The dispatcher refused the held input and withdrew its intent; the
    // observer leaves its continuation queued (nothing else re-admits it).
    withdraw(&lab, message).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Queued
    );
    lab.case.restart().await;
    let passes = release_all(&lab, false).await;
    assert_eq!(released(&passes), vec![(message.to_string(), true)]);
    assert_eq!(held_rows(&lab, message).await, 0);
    assert_eq!(queued(&lab, message).await, (key, "queued".into()));
    // Exactly once: later passes and restarts release nothing more.
    for _ in 0..2 {
        assert!(released(&release_all(&lab, false).await).is_empty());
        lab.case.restart().await;
    }
    dispatch(&lab, message).await;
    let text = lab.case.start_turn_text(&lab.c, "turn-2").await;
    let (run, input) = lab.case.running_run(&lab.c).await;
    assert_eq!(input, message);
    assert!(text.contains(SYSTEM_TEXT), "{text}");
    assert!(!text.contains("[Held during an Orkestr update"), "{text}");
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    let k = continuation(&lab, task).await;
    assert_eq!((k.state, k.run_id), (ContinuationState::Started, Some(run)));
    assert_eq!(runs_of(&lab, message).await, 1);
    // The same continuation ran: no new system input, nothing more admitted.
    assert_eq!(
        lab.count("SELECT count(*) FROM messages WHERE substr(request_key,1,14)='ledger-system:'")
            .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_parked_system_continuation_runs_after_the_resume_with_the_scheduled_note() {
    let (lab, task, message) = held_by(RELEASE).await;
    // The cut turn's resume may still come: it parks, its intent queued.
    let passes = release_all(&lab, true).await;
    assert!(released(&passes).is_empty());
    let event: String =
        sqlx::query_scalar("SELECT event_id FROM reasoning_inbox WHERE message_id=?")
            .bind(message.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(passes[0].parked, vec![event]);
    assert_eq!(passes[0].remaining, 1);
    assert_eq!(queued(&lab, message).await.1, "queued");
    // A newer owner message is answered first; that ends the wait.
    let newer = lab
        .message("newer", "Says newer", Some(InputAuthor::Owner))
        .await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, newer);
    lab.case.finish_turn(&lab.c, "turn-2").await;
    let passes = release_all(&lab, true).await;
    assert!(passes[0].resumed);
    assert_eq!(released(&passes), vec![(message.to_string(), false)]);
    let text = lab.case.start_turn_text(&lab.c, "turn-3").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, message);
    assert!(text.contains(TIMER_NOTE), "{text}");
    assert!(!text.contains(MESSAGE_NOTE), "{text}");
    assert!(text.contains(SYSTEM_TEXT), "{text}");
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Started
    );
    lab.finish().await;
}

#[tokio::test]
async fn an_owner_or_operator_stop_keeps_the_system_continuation_held() {
    // The owner's web Stop key is a canonical UUID; `lead-…` is an operator's.
    for key in [Uuid::new_v4().to_string(), "lead-stop-synthetic".to_owned()] {
        let (lab, task, message) = held_by(&key).await;
        withdraw(&lab, message).await;
        for wait in [false, true] {
            assert!(released(&release_all(&lab, wait).await).is_empty());
        }
        assert_eq!(held_rows(&lab, message).await, 1);
        assert_eq!(queued(&lab, message).await.1, "withdrawn");
        assert_eq!(
            continuation(&lab, task).await.state,
            ContinuationState::Queued
        );
        lab.finish().await;
    }
}
