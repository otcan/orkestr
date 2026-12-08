//! Recovery of a web answer's continuation (ORK-886): a dropped window
//! intent or a full queue holds it visibly, the owner's resume retries it,
//! and the owner's own message is never queued or retired by the ledger.
use super::tests_continue::{LEDGER_INPUTS, UNLINKED_INPUTS, WINDOW_INTENTS};
use super::tests_continue_control::{continuation, inbox};
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::{InputAuthor, MAX_QUEUED_WINDOW_REQUESTS};

#[tokio::test]
async fn a_dropped_intent_holds_the_continuation_and_the_owner_retry_replaces_its_input() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let first = lab
        .owner("w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap()
        .continuation
        .unwrap()
        .message_id
        .unwrap();
    // The dispatcher withdrew the intent (its fence failed at dispatch); the
    // input still waits and nothing would ever run it.
    sqlx::query("UPDATE execution_window_queue SET state='withdrawn',withdrawal='input_unavailable' WHERE message_id=?")
        .bind(first.to_string()).execute(&lab.store().pool).await.unwrap();
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    let k = continuation(&lab, task).await;
    assert_eq!(
        (k.state, k.hold, k.message_id),
        (
            ContinuationState::Held,
            Some(ContinuationHold::SourceSuperseded),
            Some(first)
        )
    );
    assert_eq!(
        lab.detail(task).await.task.display,
        DisplayState::NeedsRecovery
    );
    // The owner's resume retries: the stale input is retired, a fresh one queued.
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
    assert_ne!(k.message_id, Some(first));
    assert_eq!(inbox(&lab, first).await.0, "retired");
    assert_eq!(lab.count(LEDGER_INPUTS).await, 2);
    assert_eq!(lab.count(UNLINKED_INPUTS).await, 0);
    assert_eq!(lab.count(WINDOW_INTENTS).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_full_window_queue_keeps_the_answer_and_the_owner_retry_queues_it() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    for n in 0..MAX_QUEUED_WINDOW_REQUESTS {
        lab.case
            .message(&lab.c, &format!("fill-{n}"), "filler", None, true)
            .await;
    }
    sqlx::query("INSERT INTO execution_window_queue(owner_id,conversation_id,request_key,semantic_digest,message_id,event_id,input_request_key,state,queued_at_ms) SELECT m.owner_id,m.conversation_id,'test-fill:'||m.id,'synthetic',m.id,e.id,m.request_key,'queued',0 FROM messages m JOIN events e ON e.message_id=m.id WHERE substr(m.request_key,1,5)='fill-'")
        .execute(&lab.store().pool).await.unwrap();
    let answered = lab
        .owner("w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    assert!(answered.applied);
    let k = answered.continuation.unwrap();
    assert_eq!(
        (k.state, k.hold),
        (ContinuationState::Held, Some(ContinuationHold::QueueFull))
    );
    assert_eq!(lab.count(LEDGER_INPUTS).await, 0);
    sqlx::query("UPDATE execution_window_queue SET state='withdrawn',withdrawal='admission_refused' WHERE substr(request_key,1,10)='test-fill:'")
        .execute(&lab.store().pool).await.unwrap();
    let retried = lab
        .owner("r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert_eq!(
        retried.continuation.unwrap().state,
        ContinuationState::Queued
    );
    assert_eq!(lab.count(WINDOW_INTENTS).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn the_owners_own_message_is_never_queued_or_retired_by_the_ledger() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let message = lab
        .message("wa-1", "R-1: Main street 1", Some(InputAuthor::Owner))
        .await;
    let carried = lab
        .whatsapp("wa-cmd-1", respond(r.id, 1, text("Main street 1")), message)
        .await
        .unwrap()
        .continuation
        .unwrap();
    assert_eq!(carried.state, ContinuationState::Carried);
    lab.next_turn("turn-2").await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Started
    );
    // The runtime re-queues the message: back to carried, never queued.
    sqlx::query(
        "UPDATE reasoning_inbox SET state='queued',admitted_run_id=NULL WHERE message_id=?",
    )
    .bind(message.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    let k = continuation(&lab, task).await;
    assert_eq!(
        (k.state, k.run_id, k.message_id),
        (ContinuationState::Carried, None, Some(message))
    );
    // Even a queued row naming the owner's own message keeps it: a pause
    // never retires anything but the ledger's own input.
    sqlx::query("UPDATE ledger_continuations SET state='queued' WHERE id=?")
        .bind(k.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let paused = lab
        .owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert_eq!(
        (paused.applied, paused.note.as_deref()),
        (true, Some("already_started"))
    );
    assert_eq!(inbox(&lab, message).await.0, "queued");
    assert_eq!(
        continuation(&lab, task).await.state,
        ContinuationState::Queued
    );
    lab.finish().await;
}
