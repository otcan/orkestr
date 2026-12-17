//! A task ledger system continuation (ORK-896) held by the release train's
//! Hold-mode Stop boundary (ORK-902). It has no sender who could send it
//! again, so the release of the accepted cut's holds carries it like a timer
//! occurrence: after the cut turn's resume, once, in queue order, and a
//! `ledger-window:` intent the dispatcher withdrew goes back in line under
//! its own key. Its ledger continuation stays `queued` meanwhile. An owner or
//! operator Stop keeps holding it, also one after the cut. Passed over at
//! the cut, it never runs, and its task's owner is asked for direction once.
use super::tests_continue_control::continuation;
use super::tests_fixture::*;
use super::tests_rebind::{dispatch, inspect, queued, runs_of, withdraw};
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use crate::{CutPassRule, CutReleasePass};
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::{InputAuthor, MessageInput, RunId};
use std::collections::HashSet;

pub(super) const HOUR: i64 = 3_600_000;
/// The release train's Stop key for the running turn (`release-<head>-<run>`).
pub(super) const RELEASE: &str = "release-0123456789ab-{run}";
pub(super) const SYSTEM_TEXT: &str = "[Automatic continuation by the system, not an owner message]";
const TIMER_NOTE: &str = "[Held during an Orkestr update: this scheduled task was due";
const MESSAGE_NOTE: &str = "[Held during an Orkestr update: the message(s) below";

/// One pass over every candidate cut.
pub(super) async fn release_all(lab: &Lab, wait_for_resume: bool) -> Vec<CutReleasePass> {
    let rule = CutPassRule {
        wait_for_resume,
        pass_blockers: false,
    };
    release_all_by(lab, rule, &HashSet::new()).await
}

/// One pass under `rule` over every candidate cut; `skip`: inputs whose
/// restore backs off.
async fn release_all_by(
    lab: &Lab,
    rule: CutPassRule,
    skip: &HashSet<String>,
) -> Vec<CutReleasePass> {
    let store = lab.store();
    let mut passes = Vec::new();
    for cut in store
        .cut_release_candidates(None, now_ms() + 60_000, 50)
        .await
        .unwrap()
    {
        passes.push(
            store
                .release_cut_holds(&cut.boundary_event_id, rule, skip, 50)
                .await
                .unwrap(),
        );
    }
    passes
}

pub(super) fn released(passes: &[CutReleasePass]) -> Vec<(String, bool)> {
    passes
        .iter()
        .flat_map(|p| p.released.iter())
        .map(|h| (h.message_id.clone(), h.restored_intent))
        .collect()
}

pub(super) async fn held_rows(lab: &Lab, message: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM production_held_inputs WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

/// A due wait of a fresh task, admitted by the timer supervisor behind the
/// running turn: the `ledger-system:` input with its queued `ledger-window:`
/// intent.
pub(super) async fn system_input(lab: &Lab) -> (LedgerTaskId, Uuid) {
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
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().admitted,
        1
    );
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
pub(super) async fn held_by(key: &str) -> (Lab, LedgerTaskId, Uuid) {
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
async fn a_held_system_continuation_is_released_while_the_host_result_stays_deferred() {
    let lab = Lab::new().await;
    let (_, system) = system_input(&lab).await;
    let operation = Uuid::new_v4();
    let result = lab
        .store()
        .admit_authenticated_attributed(
            lab.case.token(),
            lab.case.owner(),
            &lab.c,
            &MessageInput {
                client_message_id: format!("automatic-host-result-{operation}"),
                text: format!("Host tool result for operation {operation}. Synthetic result."),
            },
            None,
            Some(0),
            Some(&RunId(lab.run)),
            Some(InputAuthor::V1Agent),
            None,
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0;
    lab.case
        .stop_turn(
            &lab.c,
            &RELEASE.replace("{run}", &lab.run.to_string()),
            Cut::Guarded,
        )
        .await;
    assert_eq!(
        released(&release_all(&lab, false).await),
        vec![(system.to_string(), false)]
    );
    assert_eq!(held_rows(&lab, system).await, 0);
    assert_eq!(held_rows(&lab, result).await, 1);
    assert!(release_all(&lab, false).await.is_empty());
    lab.case.finish().await;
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

#[tokio::test]
async fn a_later_owner_stop_keeps_the_release_cuts_system_input_held() {
    let (lab, task, message) = held_by(RELEASE).await;
    // A newer owner message runs after the cut (it ends the wait for the
    // resume), and the owner stops that turn: his Stop covers the input.
    let newer = lab
        .message("newer", "Says newer", Some(InputAuthor::Owner))
        .await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, newer);
    let owner_stop = Uuid::new_v4().to_string();
    lab.case
        .stop_turn(&lab.c, &owner_stop, Cut::Owner { hold: true })
        .await;
    // Neither the end of the resume wait nor of the blocker wait releases or
    // passes it over: it stays held for the owner, and blocks nothing else.
    for (wait_for_resume, pass_blockers) in [(true, false), (false, false), (false, true)] {
        let rule = CutPassRule {
            wait_for_resume,
            pass_blockers,
        };
        let passes = release_all_by(&lab, rule, &HashSet::new()).await;
        assert!(released(&passes).is_empty());
        assert!(passes[0].skipped.is_empty());
        let blocked = passes[0].blocked.as_ref().map(|h| h.message_id.clone());
        assert_eq!(blocked, Some(message.to_string()));
        assert_eq!(passes[0].remaining, 0);
    }
    assert_eq!(held_rows(&lab, message).await, 1);
    assert_eq!(inspect(&lab, message).await, Err(RuntimeStoreError::Fenced));
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Queued
    );
    assert_eq!(runs_of(&lab, message).await, 0);
    lab.finish().await;
}

/// The cut passes `message` over: its intent restore (the dispatcher
/// withdrew it) still backs off when the wait for a blocker ends. It is
/// retired with `cut-pass:`.
pub(super) async fn pass_over(lab: &Lab, message: Uuid) {
    let event: String =
        sqlx::query_scalar("SELECT event_id FROM reasoning_inbox WHERE message_id=?")
            .bind(message.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    let rule = CutPassRule {
        wait_for_resume: false,
        pass_blockers: true,
    };
    let passes = release_all_by(lab, rule, &HashSet::from([event])).await;
    assert!(released(&passes).is_empty());
    let skipped: Vec<String> = passes[0]
        .skipped
        .iter()
        .map(|h| h.message_id.clone())
        .collect();
    assert_eq!(skipped, vec![message.to_string()]);
    let key: String =
        sqlx::query_scalar("SELECT request_key FROM owner_input_retirements WHERE message_id=?")
            .bind(message.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert!(key.starts_with("cut-pass:"), "{key}");
}

/// The owner's one `direction` request of the conversation.
pub(super) async fn direction(lab: &Lab) -> LedgerRequest {
    let row = sqlx::query("SELECT * FROM ledger_requests WHERE kind='direction'")
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    super::rows::request(&row).unwrap()
}

#[tokio::test]
async fn a_system_input_passed_over_at_the_cut_asks_the_owner_once_and_never_runs() {
    let (mut lab, task, message) = held_by(RELEASE).await;
    withdraw(&lab, message).await;
    pass_over(&lab, message).await;
    // The pass asked the owner once for the task, in Needs you; the observer
    // cancels the continuation.
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Cancelled
    );
    let asked = direction(&lab).await;
    let short_ref = lab.detail(task).await.task.short_ref;
    assert_eq!(
        (asked.task_id, asked.state, asked.blocking),
        (Some(task), RequestState::Open, true)
    );
    assert!(
        asked.question.starts_with(&format!(
            "An automatic continuation of {short_ref} could not be put back in line during an Orkestr update; the next step was a scheduled check."
        )),
        "{}",
        asked.question
    );
    let overview = lab
        .store()
        .ledger_overview(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    assert!(overview.needs_you.iter().any(|n| n.request.id == asked.id));
    // Once, across passes and restarts; nothing is scheduled again or run.
    for _ in 0..2 {
        assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
        lab.case.restart().await;
    }
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap(),
        crate::LedgerSystemTick::default()
    );
    for (sql, expected) in [
        (
            "SELECT count(*) FROM ledger_requests WHERE kind='direction'",
            1,
        ),
        (
            "SELECT count(*) FROM ledger_system_continuations WHERE state='scheduled'",
            0,
        ),
        (
            "SELECT count(*) FROM messages WHERE substr(request_key,1,14)='ledger-system:'",
            1,
        ),
    ] {
        assert_eq!(lab.count(sql).await, expected, "{sql}");
    }
    assert_eq!(runs_of(&lab, message).await, 0);
    lab.finish().await;
}
