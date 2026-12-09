//! The guarded Stop route in Hold mode, as the release train and operators
//! call it, cuts a Stop boundary that holds every queued input
//! (`production_held_inputs`). A ledger answer held only by system Stops'
//! boundaries is released and rebound once. An owner Stop's boundary, also
//! one recorded after the system Stop, keeps it held, and a retired input is
//! never released.
use super::tests_continue_control::{continuation, inbox};
use super::tests_fixture::*;
use super::tests_rebind::*;
use super::tests_rebind_release::{in_turn_order, resume};
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::{InputAuthor, MessageId, OwnerInputRetirementRequest};

async fn held_rows(lab: &Lab, message: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM production_held_inputs WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

/// The cancellation event of `run`: the boundary its Stop cut.
async fn boundary(lab: &Lab, run: Uuid) -> String {
    sqlx::query_scalar("SELECT event_id FROM production_cancellations WHERE run_id=?")
        .bind(run.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

/// An answer queued behind the running turn, which `key` then stops through
/// the guarded route in Hold mode. The dispatcher refuses the held input and
/// withdraws its intent; the observer holds the continuation.
async fn held_by(key: &str) -> (Lab, LedgerTaskId, Uuid, Uuid) {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    let key = key.replace("{run}", &source.to_string());
    lab.case.stop_turn(&lab.c, &key, Cut::Guarded).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(inspect(&lab, answer).await, Err(RuntimeStoreError::Fenced));
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    held(&lab, task, answer).await;
    (lab, task, answer, source)
}

const RELEASE: &str = "release-0123456789ab-{run}";

#[tokio::test]
async fn a_release_hold_is_released_and_the_answer_rebound_once_across_restarts() {
    let (mut lab, task, answer, source) = held_by(RELEASE).await;
    let (key, _) = queued(&lab, answer).await;
    lab.case.restart().await;
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    assert_eq!(held_rows(&lab, answer).await, 0);
    assert_eq!(queued(&lab, answer).await, (key, "queued".into()));
    let cause: String = sqlx::query_scalar(
        "SELECT command_id FROM ledger_events WHERE event='continuation.rebound'",
    )
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(
        cause,
        format!(
            "{};released-hold={}",
            release_key(source),
            boundary(&lab, source).await
        )
    );
    for _ in 0..2 {
        lab.case.restart().await;
        quiet(&lab).await;
    }
    dispatch(&lab, answer).await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    let (run, input) = lab.case.running_run(&lab.c).await;
    assert_eq!(input, answer);
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    let k = continuation(&lab, task).await;
    assert_eq!((k.state, k.run_id), (ContinuationState::Started, Some(run)));
    quiet(&lab).await;
    assert_eq!(runs_of(&lab, answer).await, 1);
    assert_eq!(events(&lab, "continuation.rebound").await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn forced_release_and_operator_holds_are_released_too() {
    for key in ["forced-release-20261209-synthetic", "lead-stop-synthetic"] {
        let (lab, _, answer, _) = held_by(key).await;
        assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
        assert_eq!(held_rows(&lab, answer).await, 0);
        assert_eq!(inspect(&lab, answer).await, Ok(()));
        lab.case.start_turn(&lab.c, "turn-2").await;
        assert_eq!(lab.case.running_run(&lab.c).await.1, answer);
        assert_eq!(runs_of(&lab, answer).await, 1);
        lab.finish().await;
    }
}

#[tokio::test]
async fn an_owner_stop_hold_is_never_released() {
    // The owner's web Stop key is a canonical UUID.
    let (lab, task, answer, _) = held_by(&Uuid::new_v4().to_string()).await;
    for _ in 0..2 {
        assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    }
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(inbox(&lab, answer).await.0, "queued");
    lab.finish().await;
}

#[tokio::test]
async fn an_owner_stop_after_the_system_stop_keeps_the_hold() {
    let (lab, task, answer, _) = held_by(RELEASE).await;
    // A later owner message runs on the same session, and the owner stops
    // that turn: its boundary covers the held answer too (no second hold row).
    let later = lab
        .message("later", "Something else", Some(InputAuthor::Owner))
        .await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, later);
    lab.case
        .stop_turn(
            &lab.c,
            &Uuid::new_v4().to_string(),
            Cut::Owner { hold: true },
        )
        .await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    for _ in 0..2 {
        assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    }
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn a_held_input_the_owner_retired_is_never_released() {
    let (mut lab, task, answer, _) = held_by(RELEASE).await;
    lab.store()
        .retire_owner_input_for_browser(
            lab.case.browser(),
            &lab.c,
            &MessageId(answer),
            &OwnerInputRetirementRequest {
                request_key: "hand-retire-1".into(),
                reason: "Retired by hand".into(),
            },
        )
        .await
        .unwrap();
    for _ in 0..2 {
        quiet(&lab).await;
        lab.case.restart().await;
    }
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn a_held_answer_and_the_release_resume_both_run_once() {
    let (lab, _, answer, source) = held_by(RELEASE).await;
    // The train's resume of the cut turn, admitted after the cut: not held.
    let resumed = resume(&lab, source, "release-resume-1").await;
    assert_eq!(held_rows(&lab, resumed).await, 0);
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    assert_eq!(inspect(&lab, answer).await, Ok(()));
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    in_turn_order(&lab, answer, resumed).await;
    lab.finish().await;
}

#[tokio::test]
async fn with_the_real_boundary_a_handoff_or_a_spent_rebind_retires_visibly() {
    // A provider handoff after the cut: retired, the hold row stays.
    let (lab, task, answer, _) = held_by(RELEASE).await;
    sqlx::query("INSERT INTO conversation_settings(conversation_id,owner_id,revision,provider,honor_no_reply,provider_generation,updated_at_ms) VALUES(?,?,1,'codex',0,1,0) ON CONFLICT(conversation_id) DO UPDATE SET provider_generation=provider_generation+1")
        .bind(lab.c.to_string()).bind(lab.case.owner().to_string())
        .execute(&lab.store().pool).await.unwrap();
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    quiet(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(events(&lab, "continuation.input_retired").await, 1);
    lab.finish().await;
    // Rebound once, withdrawn again: the rebind is spent.
    let (lab, task, answer, _) = held_by(RELEASE).await;
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    quiet(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(events(&lab, "continuation.rebound").await, 1);
    assert_eq!(events(&lab, "continuation.input_retired").await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn with_the_real_boundary_a_paused_task_keeps_its_answer_held() {
    let (lab, task, answer, _) = held_by(RELEASE).await;
    let paused = lab
        .owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(paused.applied);
    quiet(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    lab.finish().await;
}
