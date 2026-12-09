//! The release train's one resume of a cut turn (ORK-792) next to ledger
//! answers given after the cut (ORK-886): an answer behind a queued resume is
//! queued, a paused or replaced answer still leaves the resume its turn, and
//! a second resume is still refused.
use super::tests_continue_control::inbox;
use super::tests_fixture::*;
use super::tests_rebind::*;
use super::tests_rebind_release::{fenced_to, in_turn_order, resume};
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use crate::source_context::ReleasedContinuation;
use orkestr_v2_contracts::{InputAuthor, MessageInput, RunId};

/// The train's resume of `run`, or the store's refusal.
async fn try_resume(lab: &Lab, run: Uuid, key: &str) -> std::result::Result<Uuid, String> {
    let grant = ReleasedContinuation {
        source_run_id: RunId(run),
        provider_generation: 0,
    };
    lab.store()
        .admit_authenticated_attributed(
            lab.case.token(),
            lab.case.owner(),
            &lab.c,
            &MessageInput {
                client_message_id: key.into(),
                text: "Continue the turn the release interrupted.".into(),
            },
            None,
            Some(0),
            Some(&RunId(run)),
            Some(InputAuthor::V1Agent),
            Some(&grant),
        )
        .await
        .map(|a| a.receipt.message_id.0)
        .map_err(|e| format!("{e:?}"))
}

/// A conversation whose asking turn the train cut before the owner answered.
async fn cut_before_the_answer() -> (Lab, LedgerTaskId, RequestRef, Uuid) {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let source = lab.run;
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    (lab, task, r, source)
}

#[tokio::test]
async fn a_paused_answer_after_the_cut_leaves_the_resume_its_turn() {
    let (lab, task, r, source) = cut_before_the_answer().await;
    let answer = answered(&lab, r.id).await;
    lab.owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    let resumed = try_resume(&lab, source, "release-resume-1").await;
    assert!(
        resumed.is_ok(),
        "resume refused after a paused answer: {resumed:?}"
    );
    let resumed = resumed.unwrap();
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, resumed);
    lab.finish().await;
}

#[tokio::test]
async fn a_paused_answer_after_the_cut_keeps_the_queued_resume() {
    let (lab, task, r, source) = cut_before_the_answer().await;
    let resumed = try_resume(&lab, source, "release-resume-1").await.unwrap();
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    let answer = answered(&lab, r.id).await;
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    lab.owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    lab.finish().await;
}

#[tokio::test]
async fn an_answer_after_the_cut_behind_a_queued_resume_is_queued_and_both_run() {
    let (lab, _, r, source) = cut_before_the_answer().await;
    let resumed = try_resume(&lab, source, "release-resume-1").await.unwrap();
    // Admitted and queued, not held: the resume came first.
    let answer = answered(&lab, r.id).await;
    assert_eq!(fenced_to(&lab, answer).await, source.to_string());
    assert_eq!(queued(&lab, answer).await.1, "queued");
    assert_eq!(inspect(&lab, answer).await, Ok(()));
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    in_turn_order(&lab, resumed, answer).await;
    lab.finish().await;
}

#[tokio::test]
async fn a_replaced_answer_after_the_cut_keeps_the_resume_and_both_run() {
    let (lab, task, r, source) = cut_before_the_answer().await;
    let resumed = try_resume(&lab, source, "release-resume-1").await.unwrap();
    let answer = answered(&lab, r.id).await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    held(&lab, task, answer).await;
    // The owner's Resume replaces it while the train's resume still waits.
    let retried = lab
        .owner("r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    let k = retried.continuation.unwrap();
    assert_eq!(k.state, ContinuationState::Queued);
    let fresh = k.message_id.unwrap();
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(fenced_to(&lab, fresh).await, source.to_string());
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    assert_eq!(inspect(&lab, fresh).await, Ok(()));
    in_turn_order(&lab, resumed, fresh).await;
    lab.finish().await;
}

#[tokio::test]
async fn a_second_resume_is_refused_beside_the_answer() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, answer);
    let first = try_resume(&lab, source, "release-resume-1").await.unwrap();
    assert!(try_resume(&lab, source, "release-resume-2").await.is_err());
    lab.case.finish_turn(&lab.c, "turn-2").await;
    assert!(try_resume(&lab, source, "release-resume-3").await.is_err());
    assert_eq!(inspect(&lab, first).await, Ok(()));
    lab.case.start_turn(&lab.c, "turn-3").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, first);
    assert!(try_resume(&lab, source, "release-resume-4").await.is_err());
    assert_eq!(runs_of(&lab, first).await, 1);
    // Replaying the admitted resume returns it; nothing new is admitted.
    let other = resume(&lab, source, "release-resume-1").await;
    assert_eq!(other, first, "the same key replays the one admitted resume");
    lab.finish().await;
}
