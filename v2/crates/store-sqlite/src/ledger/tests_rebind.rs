//! A web answer queued behind a turn that a Stop cut (ORK-886 follow-up):
//! a system Stop hands the same input to the next turn exactly once, across
//! restarts, whether or not a later turn already ran. An owner Stop or a
//! handoff keeps it held. An answer the dispatcher already withdrew is
//! re-queued once, or retired visibly when it can never run. An input the
//! owner retired is never rebound.
use super::tests_continue_control::{continuation, inbox};
use super::tests_fixture::*;
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::{
    EventId, ExecutionWindowRequest, InputAuthor, MessageId, OwnerInputRetirementRequest,
    QueuedWindowWithdrawal,
};

/// The release train's key for a Stop of `run` (`release-<head>-<run>`).
pub(super) fn release_key(run: Uuid) -> String {
    format!("release-0123456789ab-{run}")
}

/// The owner's web answer to `request`: its owner-authored input.
pub(super) async fn answered(lab: &Lab, request: LedgerRequestId) -> Uuid {
    let receipt = lab
        .owner("w1", respond(request, 1, text("Main street 1")))
        .await
        .unwrap();
    let k = receipt.continuation.unwrap();
    assert_eq!(k.state, ContinuationState::Queued);
    k.message_id.unwrap()
}

/// The window request the dispatcher rebuilds from the input's queue row
/// (no window yet in these conversations).
pub(super) async fn intent(lab: &Lab, message: Uuid) -> ExecutionWindowRequest {
    let (key, event, input): (String, String, String) = sqlx::query_as(
        "SELECT request_key,event_id,input_request_key FROM execution_window_queue WHERE message_id=?",
    )
    .bind(message.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    ExecutionWindowRequest {
        request_key: key,
        input_message_id: MessageId(message),
        input_event_id: EventId(Uuid::parse_str(&event).unwrap()),
        input_request_key: input,
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    }
}

/// `(request_key, state)` of the input's one queue row.
pub(super) async fn queued(lab: &Lab, message: Uuid) -> (String, String) {
    sqlx::query_as("SELECT request_key,state FROM execution_window_queue WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

/// The dispatcher's source check for the input's intent.
pub(super) async fn inspect(
    lab: &Lab,
    message: Uuid,
) -> std::result::Result<(), RuntimeStoreError> {
    let request = intent(lab, message).await;
    lab.store()
        .inspect_execution_window_request_authenticated(lab.case.browser(), &lab.c, &request)
        .await
        .map(|_| ())
}

/// The dispatcher admits the input's intent into a new window.
pub(super) async fn dispatch(lab: &Lab, message: Uuid) {
    assert_eq!(inspect(lab, message).await, Ok(()));
    let request = intent(lab, message).await;
    lab.store()
        .admit_execution_window_authenticated(lab.case.browser(), &lab.c, &request)
        .await
        .unwrap();
    assert_eq!(queued(lab, message).await.1, "dispatched");
}

/// The dispatcher drops the intent because its fence failed (as it did
/// before this rule, or as it still does after an owner Stop or a handoff).
pub(super) async fn withdraw(lab: &Lab, message: Uuid) {
    let request = intent(lab, message).await;
    lab.store()
        .withdraw_queued_execution_window_authenticated(
            lab.case.browser(),
            &lab.c,
            &request.request_key,
            QueuedWindowWithdrawal::InputUnavailable,
        )
        .await
        .unwrap();
    assert_eq!(queued(lab, message).await.1, "withdrawn");
}

pub(super) async fn events(lab: &Lab, event: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM ledger_events WHERE event=?")
        .bind(event)
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

pub(super) async fn runs_of(lab: &Lab, message: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM production_runs WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

pub(super) async fn held(lab: &Lab, task: LedgerTaskId, message: Uuid) {
    let k = continuation(lab, task).await;
    assert_eq!(
        (k.state, k.hold, k.message_id),
        (
            ContinuationState::Held,
            Some(ContinuationHold::SourceSuperseded),
            Some(message)
        )
    );
}

/// Both passes find nothing, twice.
pub(super) async fn quiet(lab: &Lab) {
    for _ in 0..2 {
        assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
        assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    }
}

#[tokio::test]
async fn a_release_cut_hands_the_queued_answer_to_the_next_turn_once_across_restarts() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    let fenced: String =
        sqlx::query_scalar("SELECT source_run_id FROM source_admission_fences WHERE message_id=?")
            .bind(answer.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(fenced, source.to_string());
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    let (state, key): (String, String) = sqlx::query_as("SELECT r.state,c.request_key FROM production_runs r JOIN production_cancellations c ON c.run_id=r.id WHERE r.id=?")
        .bind(source.to_string()).fetch_one(&lab.store().pool).await.unwrap();
    assert_eq!(
        (state.as_str(), key),
        (
            "cancelled",
            format!("release_train/{}", release_key(source))
        )
    );
    // The owner writes again after the cut.
    let later = lab
        .message("later", "And the colour?", Some(InputAuthor::Owner))
        .await;
    // Two restarts: nothing was withdrawn, so neither pass has work.
    for _ in 0..2 {
        lab.case.restart().await;
        quiet(&lab).await;
    }
    // The dispatcher's fence check after the restart admits the same intent.
    let original = queued(&lab, answer).await.0;
    dispatch(&lab, answer).await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    let (run, input) = lab.case.running_run(&lab.c).await;
    assert_eq!(input, answer);
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    let k = continuation(&lab, task).await;
    assert_eq!((k.state, k.run_id), (ContinuationState::Started, Some(run)));
    // Exactly once: one intent under its own key, one run, no rebind needed.
    lab.case.restart().await;
    quiet(&lab).await;
    assert_eq!(queued(&lab, answer).await, (original, "dispatched".into()));
    assert_eq!(runs_of(&lab, answer).await, 1);
    assert_eq!(
        inbox(&lab, answer).await,
        ("consumed".into(), Some(run.to_string()))
    );
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    // The later owner message gets its own turn next.
    lab.next_turn("turn-3").await;
    assert_eq!(lab.input, later);
    lab.finish().await;
}

#[tokio::test]
async fn a_platform_cut_also_hands_the_answer_on() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    lab.case
        .stop_turn(&lab.c, "execution-window-work-deadline", Cut::Platform)
        .await;
    dispatch(&lab, answer).await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, answer);
    lab.finish().await;
}

#[tokio::test]
async fn an_owner_stop_of_the_source_turn_keeps_the_answer_held() {
    for hold in [false, true] {
        let lab = Lab::new().await;
        let task = lab.task("report").await;
        let r = lab.open("ask-1", ask("address", Some(task))).await;
        let answer = answered(&lab, r.id).await;
        // The owner's web Stop: its key is a canonical UUID.
        let key = Uuid::new_v4().to_string();
        lab.case.stop_turn(&lab.c, &key, Cut::Owner { hold }).await;
        assert_eq!(inspect(&lab, answer).await, Err(RuntimeStoreError::Fenced));
        withdraw(&lab, answer).await;
        assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
        held(&lab, task, answer).await;
        for _ in 0..2 {
            assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
        }
        // Held as before: the input waits for the owner's Resume, no new intent.
        held(&lab, task, answer).await;
        assert_eq!(inbox(&lab, answer).await.0, "queued");
        assert_eq!(queued(&lab, answer).await.1, "withdrawn");
        assert_eq!(events(&lab, "continuation.rebound").await, 0);
        assert_eq!(events(&lab, "continuation.input_retired").await, 0);
        lab.finish().await;
    }
}

#[tokio::test]
async fn an_answer_held_before_the_fix_is_rebound_once_and_runs_once() {
    // The live shape: a release cut, then the dispatcher withdrew the intent
    // (input_unavailable) and the observer held the continuation, while the
    // owner's input stayed queued.
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    let (key, _) = queued(&lab, answer).await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    held(&lab, task, answer).await;
    assert_eq!(
        lab.detail(task).await.task.display,
        DisplayState::NeedsRecovery
    );
    lab.case.restart().await;
    // Rebound once: the same input, its own intent back in line.
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));
    let k = continuation(&lab, task).await;
    assert_eq!(
        (k.state, k.hold, k.message_id),
        (ContinuationState::Queued, None, Some(answer))
    );
    assert_eq!(queued(&lab, answer).await, (key, "queued".into()));
    let (actor, cause): (String, String) = sqlx::query_as(
        "SELECT actor,command_id FROM ledger_events WHERE event='continuation.rebound'",
    )
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(
        (actor.as_str(), cause),
        ("system", format!("release_train/{}", release_key(source)))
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
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Started
    );
    quiet(&lab).await;
    assert_eq!(runs_of(&lab, answer).await, 1);
    assert_eq!(inbox(&lab, answer).await.1, Some(run.to_string()));
    assert_eq!(events(&lab, "continuation.rebound").await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM messages WHERE substr(request_key,1,7)='ledger:'")
            .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_turn_that_already_ran_after_the_cut_does_not_stop_the_rebind() {
    let mut lab = Lab::new().await;
    // One turn per input, so the earlier owner message runs on its own.
    sqlx::query("INSERT INTO conversation_settings(conversation_id,owner_id,revision,provider,honor_no_reply,provider_generation,updated_at_ms,deep_grouping) VALUES(?,?,1,'codex',0,0,0,0)")
        .bind(lab.c.to_string()).bind(lab.case.owner().to_string())
        .execute(&lab.store().pool).await.unwrap();
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let earlier = lab
        .message("earlier", "One more thing", Some(InputAuthor::Owner))
        .await;
    let answer = answered(&lab, r.id).await;
    let source = lab.run;
    lab.case
        .stop_turn(&lab.c, &release_key(source), Cut::ReleaseTrain)
        .await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    // A new turn on the same native session runs and succeeds after the cut
    // (as a resumed interruption does) before the answer is rebound.
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, earlier);
    lab.case.finish_turn(&lab.c, "turn-2").await;
    lab.case.restart().await;
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    quiet(&lab).await;
    dispatch(&lab, answer).await;
    lab.case.start_turn(&lab.c, "turn-3").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, answer);
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(runs_of(&lab, answer).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_handoff_after_the_cut_retires_the_answer_visibly_and_keeps_it_held() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    lab.case
        .stop_turn(&lab.c, &release_key(lab.run), Cut::ReleaseTrain)
        .await;
    // A real provider handoff: a new provider generation.
    sqlx::query("INSERT INTO conversation_settings(conversation_id,owner_id,revision,provider,honor_no_reply,provider_generation,updated_at_ms) VALUES(?,?,1,'codex',0,1,0) ON CONFLICT(conversation_id) DO UPDATE SET provider_generation=provider_generation+1")
        .bind(lab.c.to_string()).bind(lab.case.owner().to_string())
        .execute(&lab.store().pool).await.unwrap();
    assert_eq!(inspect(&lab, answer).await, Err(RuntimeStoreError::Fenced));
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    lab.case.restart().await;
    // It can never run on its source session: retired with a receipt, once.
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    quiet(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    let reason: String = sqlx::query_scalar(
        "SELECT reason FROM owner_input_retirements WHERE message_id=? AND request_key=?",
    )
    .bind(answer.to_string())
    .bind(format!("ledger-rebind:{answer}"))
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(reason, super::rebind::UNRUNNABLE);
    assert_eq!(queued(&lab, answer).await.1, "withdrawn");
    assert_eq!(events(&lab, "continuation.input_retired").await, 1);
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn a_second_withdrawal_retires_the_rebound_answer_visibly() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    lab.case
        .stop_turn(&lab.c, &release_key(lab.run), Cut::ReleaseTrain)
        .await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    // Withdrawn again: the one rebind is spent.
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    held(&lab, task, answer).await;
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
    quiet(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(queued(&lab, answer).await.1, "withdrawn");
    assert_eq!(events(&lab, "continuation.rebound").await, 1);
    assert_eq!(events(&lab, "continuation.input_retired").await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn an_input_the_owner_retired_is_never_rebound() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    lab.case
        .stop_turn(&lab.c, &release_key(lab.run), Cut::ReleaseTrain)
        .await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    // The owner's own retirement route clears the stranded input by hand.
    lab.store()
        .retire_owner_input_for_browser(
            lab.case.browser(),
            &lab.c,
            &MessageId(answer),
            &OwnerInputRetirementRequest {
                request_key: "hand-retire-1".into(),
                reason: "Retired by hand while the fix ships".into(),
            },
        )
        .await
        .unwrap();
    for _ in 0..2 {
        quiet(&lab).await;
        lab.case.restart().await;
    }
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "retired");
    assert_eq!(queued(&lab, answer).await.1, "withdrawn");
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    assert_eq!(events(&lab, "continuation.input_retired").await, 0);
    assert_eq!(inspect(&lab, answer).await, Err(RuntimeStoreError::Fenced));
    lab.finish().await;
}

#[tokio::test]
async fn a_paused_task_keeps_its_held_answer_unrebound() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = answered(&lab, r.id).await;
    lab.case
        .stop_turn(&lab.c, &release_key(lab.run), Cut::ReleaseTrain)
        .await;
    withdraw(&lab, answer).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    let paused = lab
        .owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(paused.applied);
    quiet(&lab).await;
    held(&lab, task, answer).await;
    assert_eq!(inbox(&lab, answer).await.0, "queued");
    assert_eq!(queued(&lab, answer).await.1, "withdrawn");
    assert_eq!(events(&lab, "continuation.rebound").await, 0);
    lab.finish().await;
}
