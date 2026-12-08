//! Owner pause, resume and cancel of a queued continuation input, and run
//! observation (ORK-886): an unstarted input is retired with its window
//! intent; a started one stays and is followed to its end; a finished run
//! never completes the task.
use super::tests_continue::{lab_with_turn, Web, LEDGER_INPUTS, WINDOW_INTENTS};
use super::tests_fixture::*;
use super::*;

async fn inbox(lab: &Lab, message: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT state,admitted_run_id FROM reasoning_inbox WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

async fn continuation(lab: &Lab, task: LedgerTaskId) -> LedgerContinuation {
    let detail = lab.detail(task).await;
    assert_eq!(detail.continuations.len(), 1);
    detail.continuations[0].clone()
}

#[tokio::test]
async fn pause_retires_the_unstarted_input_resume_admits_one_fresh_input_cancel_retires() {
    let lab = Lab::new().await;
    let web = Web::new(&lab).await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answered = web
        .command(&lab, "w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    let first = answered.continuation.unwrap().message_id.unwrap();
    // The agent can pause, but never retires the owner's input.
    let own = lab
        .agent("p0", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert_eq!(
        (own.applied, own.note.as_deref()),
        (true, Some("already_queued"))
    );
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Queued
    );
    // The owner's pause retires it with its window intent, in one step.
    let paused = web
        .command(&lab, "p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(paused.applied && paused.note.is_none());
    let k = continuation(&lab, task).await;
    assert_eq!(
        (k.state, k.hold, k.message_id),
        (
            ContinuationState::Held,
            Some(ContinuationHold::Paused),
            None
        )
    );
    assert_eq!(inbox(&lab, first).await.0, "retired");
    assert_eq!(lab.count(WINDOW_INTENTS).await, 0);
    let retired = format!(
        "SELECT count(*) FROM owner_input_retirements WHERE request_key='ledger-retire:{first}'"
    );
    assert_eq!(lab.count(&retired).await, 1);
    // The owner's resume admits exactly one fresh input under a new key.
    let resumed = web
        .command(&lab, "r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert!(resumed.applied);
    let again = resumed.continuation.clone().unwrap();
    assert_eq!(again.state, ContinuationState::Queued);
    let second = again.message_id.unwrap();
    assert_ne!(second, first);
    let (key, body): (String, String) =
        sqlx::query_as("SELECT request_key,text FROM messages WHERE id=?")
            .bind(second.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(key, format!("ledger:{}:r1", again.id.0));
    assert!(body.starts_with(
        "[Task ledger · T-1 Task report resumed by the owner · answer to R-1 (revision 1)]\n"
    ));
    let replay = web
        .command(&lab, "r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert!(replay.duplicate);
    assert_eq!(replay.continuation, resumed.continuation);
    assert_eq!(lab.count(LEDGER_INPUTS).await, 2);
    assert_eq!(lab.count(WINDOW_INTENTS).await, 1);
    // The owner's cancel retires the fresh input and cancels the continuation.
    let cancelled = web
        .command(&lab, "x1", control(task, TaskControlOp::Cancel, None))
        .await
        .unwrap();
    assert!(cancelled.applied && cancelled.note.is_none());
    let k = continuation(&lab, task).await;
    assert_eq!(
        (k.state, k.message_id),
        (ContinuationState::Cancelled, None)
    );
    assert_eq!(inbox(&lab, second).await.0, "retired");
    assert_eq!(lab.count(WINDOW_INTENTS).await, 0);
    assert_eq!(lab.count(LEDGER_INPUTS).await, 2);
    lab.finish().await;
}

#[tokio::test]
async fn observation_follows_the_run_and_a_finished_run_never_completes_the_task() {
    let (lab, first, web) = lab_with_turn().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answered = web
        .command(&lab, "w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    let message = answered.continuation.unwrap().message_id.unwrap();
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    // The asking turn ends; the next turn takes the owner's answer.
    lab.case.finish_turn(&lab.c, &first, "turn-1").await;
    let second = lab.case.next_turn(&lab.c, "turn-2").await;
    assert_eq!(
        inbox(&lab, message).await,
        ("consumed".into(), Some(second.run().to_string()))
    );
    // A pause now cannot retire it: it already started.
    let paused = web
        .command(&lab, "p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert_eq!(
        (paused.applied, paused.note.as_deref()),
        (true, Some("already_started"))
    );
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Queued
    );
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    let k = continuation(&lab, task).await;
    assert_eq!(
        (k.state, k.run_id),
        (ContinuationState::Started, Some(second.run()))
    );
    let linked = format!(
        "SELECT count(*) FROM ledger_task_runs WHERE task_id='{task}' AND run_id='{}'",
        second.run()
    );
    assert_eq!(lab.count(&linked).await, 1);
    let resumed = web
        .command(&lab, "r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert!(resumed.applied && resumed.continuation.is_none());
    assert_eq!(lab.detail(task).await.task.display, DisplayState::Working);
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    // The run ends: the continuation finishes, the task stays active.
    lab.case.finish_turn(&lab.c, &second, "turn-2").await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    let detail = lab.detail(task).await;
    assert_eq!(detail.continuations[0].state, ContinuationState::Finished);
    assert_eq!(
        (detail.task.lifecycle, detail.task.display),
        (TaskLifecycle::Active, DisplayState::Waiting)
    );
    assert!(detail.task.completion.is_none());
    let events: Vec<(String, String)> = sqlx::query_as("SELECT event,actor FROM ledger_events WHERE entity='continuation' AND actor='system' ORDER BY sequence")
        .fetch_all(&lab.store().pool).await.unwrap();
    assert_eq!(
        events,
        [
            ("continuation.started".into(), "system".into()),
            ("continuation.finished".into(), "system".into())
        ]
    );
    lab.finish().await;
}
