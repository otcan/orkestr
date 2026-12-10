//! A web answer next to the release train's resume of the same cut turn
//! (ORK-792, ORK-886): both run, once each, in queue order. Also covered: an
//! answer given or resumed after a system Stop is admitted, a `…:retry1`
//! intent is restored under its own key, and a native reset, a restricted
//! chat or an operator Stop's queue hold keep the answer from being rebound.
use super::tests_continue_control::{continuation, inbox};
use super::tests_fixture::*;
use super::tests_rebind::*;
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use crate::source_context::ReleasedContinuation;
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::{ExecutionWindowRequest, InputAuthor, MessageRequest, RunId};

/// The adapter's retry of its owner input with a recorded release grant.
pub(super) async fn resume(lab: &Lab, run: Uuid, key: &str) -> Uuid {
    try_resume(lab, run, key).await.unwrap()
}

pub(super) async fn try_resume(lab: &Lab, run: Uuid, key: &str) -> crate::Result<Uuid> {
    let grant = ReleasedContinuation {
        source_run_id: RunId(run),
        provider_generation: 0,
    };
    lab.store()
        .admit_message_request(
            lab.case.adapter(),
            lab.case.owner(),
            &lab.c,
            MessageRequest {
                client_message_id: key.into(),
                text: "Continue the turn the release interrupted.".into(),
                reply_to: None,
                expected_provider_generation: Some(0),
                continuation_source_run_id: Some(RunId(run)),
                author: Some(InputAuthor::Owner),
                retry_of: None,
                whatsapp_ledger_reply: None,
                owner_input_source: None,
            },
            Some(&grant),
        )
        .await
        .map(|admission| admission.receipt.message_id.0)
}

pub(super) async fn fenced_to(lab: &Lab, message: Uuid) -> String {
    sqlx::query_scalar("SELECT source_run_id FROM source_admission_fences WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

/// The running turn takes `first`; once it is accepted the next one `second`.
pub(super) async fn in_turn_order(lab: &Lab, first: Uuid, second: Uuid) {
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, first);
    lab.case.finish_turn(&lab.c, "turn-2").await;
    lab.case.start_turn(&lab.c, "turn-3").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, second);
    assert_eq!(runs_of(lab, first).await, 1);
    assert_eq!(runs_of(lab, second).await, 1);
}

#[tokio::test]
async fn the_resume_admitted_while_the_answer_runs_still_runs() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    // The answer was queued first, so its turn starts first.
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, answer);
    // The WhatsApp retry of the cut turn arrives while the ledger answer runs.
    let resumed = resume(&lab, source, "release-resume-1").await;
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    lab.case.restart().await;
    lab.case.finish_turn(&lab.c, "turn-2").await;
    lab.case.start_turn(&lab.c, "turn-3").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, resumed);
    assert_eq!(runs_of(&lab, answer).await, 1);
    assert_eq!(runs_of(&lab, resumed).await, 1);
    for _ in 0..2 {
        lab.store().ledger_observe(50).await.unwrap();
    }
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Finished
    );
    lab.finish().await;
}

#[tokio::test]
async fn the_resume_queued_before_the_answer_ran_still_runs() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    let resumed = resume(&lab, source, "release-resume-1").await;
    // Neither takes the other's place: both stay dispatchable.
    assert_eq!(inspect(&lab, answer).await, Ok(()));
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    in_turn_order(&lab, answer, resumed).await;
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    lab.finish().await;
}

#[tokio::test]
async fn an_answer_given_after_the_cut_is_admitted_and_the_resume_still_runs() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let source = lab.run;
    // The train cuts the asking turn before the owner answers; no later
    // turn exists yet.
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    let answer = answered(&lab, r.id).await;
    assert_eq!(fenced_to(&lab, answer).await, source.to_string());
    // The answer does not take the train's one resume of the cut turn.
    let resumed = resume(&lab, source, "release-resume-1").await;
    assert_eq!(inspect(&lab, answer).await, Ok(()));
    assert_eq!(inspect(&lab, resumed).await, Ok(()));
    in_turn_order(&lab, answer, resumed).await;
    lab.finish().await;
}

#[tokio::test]
async fn an_owner_resume_after_the_cut_admits_a_fresh_input_and_wins_the_race() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    held(&lab, task, answer).await;
    // The owner's Resume replaces the stranded input before the rebind pass.
    let retried = lab
        .owner("r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert_eq!(
        (retried.applied, retried.note.as_deref()),
        (true, Some("retried"))
    );
    let k = retried.continuation.unwrap();
    assert_eq!(k.state, ContinuationState::Queued);
    let fresh = k.message_id.unwrap();
    assert_ne!(fresh, answer);
    assert_eq!(fenced_to(&lab, fresh).await, source.to_string());
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    quiet(&lab).await;
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, fresh);
    lab.finish().await;
}

#[tokio::test]
async fn a_withdrawn_retry_intent_is_restored_under_its_own_key() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    lab.case
        .stop_turn(&lab.c, &release_key(lab.run), Cut::ReleaseTrain)
        .await;
    // A window released it unrun once: Core re-queued it as `…:retry1`
    // (`retry_continuation_inputs`), then the dispatcher withdrew that.
    let first = intent(&lab, answer).await;
    let retry = ExecutionWindowRequest {
        request_key: format!("{}:retry1", first.request_key),
        ..first
    };
    let digest = crate::digest(&serde_json::to_string(&retry).unwrap());
    sqlx::query(
        "UPDATE execution_window_queue SET request_key=?,semantic_digest=? WHERE message_id=?",
    )
    .bind(&retry.request_key)
    .bind(digest)
    .bind(answer.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    assert_eq!(
        queued(&lab, answer).await,
        (retry.request_key.clone(), "queued".into())
    );
    assert_eq!(inspect(&lab, answer).await, Ok(()));
    lab.finish().await;
}

#[tokio::test]
async fn a_native_reset_after_the_cut_retires_the_answer_visibly() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    // A native reset retires the session binding the answer was fenced to.
    sqlx::query("UPDATE session_bindings SET state='retired' WHERE id=(SELECT session_id FROM production_runs WHERE id=?)")
        .bind(source.to_string()).execute(&lab.store().pool).await.unwrap();
    assert_eq!(inspect(&lab, answer).await, Err(RuntimeStoreError::Fenced));
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    quiet(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(events(&lab, "continuation.input_retired").await, 1);
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn a_restricted_chat_keeps_the_answer_held_without_an_intent() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    lab.case
        .stop_turn(&lab.c, &release_key(lab.run), Cut::ReleaseTrain)
        .await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    sqlx::query("INSERT INTO restricted_threads(conversation_id,owner_id,enabled,revision,policy_json,session_id,updated_at_ms) VALUES(?,?,1,1,'{}','synthetic-restricted',0)")
        .bind(lab.c.to_string()).bind(lab.case.owner().to_string())
        .execute(&lab.store().pool).await.unwrap();
    for _ in 0..2 {
        assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    }
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "queued");
    assert_eq!(queued(&lab, answer).await.1, "withdrawn");
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn an_operator_stop_holding_the_queue_keeps_the_answer_until_the_owner_resumes() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    // An operator Stop through the guarded route cuts a Stop boundary that
    // holds every queued input, this answer included.
    lab.case
        .stop_turn(&lab.c, "lead-stop-synthetic", Cut::Owner { hold: true })
        .await;
    assert_eq!(inspect(&lab, answer).await, Err(RuntimeStoreError::Fenced));
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    for _ in 0..2 {
        assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    }
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "queued");
    // The owner's Resume releases it as a fresh input after the boundary.
    let retried = lab
        .owner("r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    let fresh = retried.continuation.unwrap().message_id.unwrap();
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(fenced_to(&lab, fresh).await, source.to_string());
    assert_eq!(inspect(&lab, fresh).await, Ok(()));
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, fresh);
    lab.finish().await;
}
