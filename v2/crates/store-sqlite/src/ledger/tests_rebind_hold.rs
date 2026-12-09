//! A task ledger answer held by the release train's Hold-mode Stop boundary
//! (ORK-886, ORK-902). The release of an accepted cut's holds
//! (`Store::release_cut_holds`; here every candidate cut is accepted, as the
//! server does for the update's cut) carries it: an answer whose intent is
//! still queued is simply released. An answer the dispatcher withdrew and the
//! observer held `source_superseded` is queued again and restored once
//! (`continuation.rebound`, whose cause names the released boundary). An
//! owner Stop, an operator Stop, a later owner Stop, a retirement, a paused
//! task or a handoff keep it held. The cut turn's resume runs first.
use super::tests_continue_control::{continuation, inbox};
use super::tests_fixture::*;
use super::tests_rebind::*;
use super::tests_rebind_release::resume;
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use crate::{CutPassRule, ReleasedHold};
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::{InputAuthor, MessageId, OwnerInputRetirementRequest};
use std::collections::HashSet;

const RELEASE: &str = "release-0123456789ab-{run}";
/// A pass that awaits no resume, and one that awaits the cut turn's resume.
const RULE: CutPassRule = CutPassRule {
    wait_for_resume: false,
    pass_blockers: false,
};
const WAIT: CutPassRule = CutPassRule {
    wait_for_resume: true,
    pass_blockers: false,
};

fn now() -> i64 {
    now_ms()
}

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

/// One pass over every candidate cut, none awaiting its resume.
async fn release_all(lab: &Lab) -> Vec<ReleasedHold> {
    let store = lab.store();
    let mut released = Vec::new();
    for cut in store
        .cut_release_candidates(None, now() + 60_000, 50)
        .await
        .unwrap()
    {
        let pass = store
            .release_cut_holds(&cut.boundary_event_id, RULE, &HashSet::new(), 50)
            .await
            .unwrap();
        released.extend(pass.released);
    }
    released
}

pub(super) async fn release(lab: &Lab) -> usize {
    release_all(lab).await.len()
}

/// An answer queued behind the running turn, which `key` then stops through
/// the guarded route in Hold mode. With `withdrawn`, the dispatcher refused
/// the held input and withdrew its intent, and the observer held the
/// continuation (the live shape).
pub(super) async fn held_by(key: &str, withdrawn: bool) -> (Lab, LedgerTaskId, Uuid, Uuid) {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    let key = key.replace("{run}", &source.to_string());
    lab.case.stop_turn(&lab.c, &key, Cut::Guarded).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(inspect(&lab, answer).await, Err(RuntimeStoreError::Fenced));
    if withdrawn {
        withdraw(&lab, answer).await;
        assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
        held(&lab, task, answer).await;
    }
    (lab, task, answer, source)
}

#[tokio::test]
async fn a_held_answer_whose_intent_still_waits_is_released_and_runs_once() {
    let (mut lab, task, answer, _) = held_by(RELEASE, false).await;
    lab.case.restart().await;
    assert_eq!(release(&lab).await, 1);
    assert_eq!(release(&lab).await, 0);
    assert_eq!(held_rows(&lab, answer).await, 0);
    assert_eq!(queued(&lab, answer).await.1, "queued");
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Queued
    );
    dispatch(&lab, answer).await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, answer);
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    quiet_release(&lab).await;
    assert_eq!(runs_of(&lab, answer).await, 1);
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn a_withdrawn_held_answer_is_rebound_once_across_restarts() {
    let (mut lab, task, answer, source) = held_by(RELEASE, true).await;
    let (key, _) = queued(&lab, answer).await;
    lab.case.restart().await;
    let released = release_all(&lab).await;
    assert_eq!(released.len(), 1);
    assert!(released[0].restored_intent);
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
        quiet_release(&lab).await;
    }
    dispatch(&lab, answer).await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    let (run, input) = lab.case.running_run(&lab.c).await;
    assert_eq!(input, answer);
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    let k = continuation(&lab, task).await;
    assert_eq!((k.state, k.run_id), (ContinuationState::Started, Some(run)));
    assert_eq!(runs_of(&lab, answer).await, 1);
    assert_eq!(events(&lab, "continuation.rebound").await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_forced_release_hold_is_released_an_operator_hold_is_kept() {
    let (lab, _, answer, _) = held_by("forced-release-20261209-synthetic", true).await;
    assert_eq!(release(&lab).await, 1);
    assert_eq!(held_rows(&lab, answer).await, 0);
    assert_eq!(inspect(&lab, answer).await, Ok(()));
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, answer);
    assert_eq!(runs_of(&lab, answer).await, 1);
    lab.finish().await;
    // An operator Stop is never a release candidate (ORK-902 review).
    let (lab, task, answer, _) = held_by("lead-stop-synthetic", true).await;
    quiet_release(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn an_owner_stop_hold_is_never_released() {
    // The owner's web Stop key is a canonical UUID.
    let (lab, task, answer, _) = held_by(&Uuid::new_v4().to_string(), true).await;
    quiet_release(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(inbox(&lab, answer).await.0, "queued");
    lab.finish().await;
}

#[tokio::test]
async fn an_owner_stop_after_the_system_stop_keeps_the_hold() {
    let (lab, task, answer, _) = held_by(RELEASE, true).await;
    // A later owner message runs on the same session, and the owner stops
    // that turn: its boundary is the current cut (no second hold row).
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
    quiet_release(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn a_held_input_the_owner_retired_is_never_released() {
    let (mut lab, task, answer, _) = held_by(RELEASE, true).await;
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
        quiet_release(&lab).await;
        lab.case.restart().await;
    }
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    lab.finish().await;
}

#[tokio::test]
async fn the_release_resume_runs_first_then_the_held_answer_once() {
    let (lab, _, answer, source) = held_by(RELEASE, true).await;
    let cut = boundary(&lab, source).await;
    // While the cut turn's resume is awaited, the answer stays held.
    let parked = lab
        .store()
        .release_cut_holds(&cut, WAIT, &HashSet::new(), 50)
        .await
        .unwrap();
    assert!(parked.released.is_empty());
    assert_eq!(parked.parked.len(), 1);
    // The train's resume of the cut turn, admitted after the cut: not held.
    let resumed = resume(&lab, source, "release-resume-1").await;
    assert_eq!(held_rows(&lab, resumed).await, 0);
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, resumed);
    // Then the answer is released and runs next, once.
    let released = lab
        .store()
        .release_cut_holds(&cut, WAIT, &HashSet::new(), 50)
        .await
        .unwrap();
    assert_eq!(released.released.len(), 1);
    assert_eq!(inspect(&lab, answer).await, Ok(()));
    lab.case.finish_turn(&lab.c, "turn-2").await;
    lab.case.start_turn(&lab.c, "turn-3").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, answer);
    assert_eq!(runs_of(&lab, resumed).await, 1);
    assert_eq!(runs_of(&lab, answer).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_handoff_or_a_paused_task_keeps_the_held_answer() {
    // A provider handoff after the cut: the restore is refused, the hold
    // stays and the continuation stays held for the owner's Resume.
    let (lab, task, answer, _) = held_by(RELEASE, true).await;
    handoff(&lab).await;
    quiet_release(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    lab.finish().await;
    // A paused task.
    let (lab, task, answer, _) = held_by(RELEASE, true).await;
    let paused = lab
        .owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(paused.applied);
    quiet_release(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(held_rows(&lab, answer).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_rebound_answer_withdrawn_again_is_retired_visibly() {
    let (lab, task, answer, _) = held_by(RELEASE, true).await;
    assert_eq!(release(&lab).await, 1);
    // Its fence fails again (a provider handoff), and the dispatcher, which
    // re-checks a released input before withdrawing it (ORK-902), withdraws.
    handoff(&lab).await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    // No hold left: the ledger rebind sees the spent rebind and retires it.
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    quiet_release(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(events(&lab, "continuation.rebound").await, 1);
    assert_eq!(events(&lab, "continuation.input_retired").await, 1);
    lab.finish().await;
}

/// A provider handoff of the conversation (a new provider generation).
async fn handoff(lab: &Lab) {
    sqlx::query("INSERT INTO conversation_settings(conversation_id,owner_id,revision,provider,honor_no_reply,provider_generation,updated_at_ms) VALUES(?,?,1,'codex',0,1,0) ON CONFLICT(conversation_id) DO UPDATE SET provider_generation=provider_generation+1")
        .bind(lab.c.to_string()).bind(lab.case.owner().to_string())
        .execute(&lab.store().pool).await.unwrap();
}

/// The cut release, the observer and the ledger rebind all find nothing, twice.
async fn quiet_release(lab: &Lab) {
    for _ in 0..2 {
        assert_eq!(release(lab).await, 0);
        assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
        assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    }
}
