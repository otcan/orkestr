//! Task control: pause and resume authority, held continuations, and the
//! cancel cascade with old replies after it.
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::InputAuthor;

#[tokio::test]
async fn pause_and_resume_keep_the_owner_in_charge() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    lab.owner("w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    let paused = lab
        .owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(paused.applied);
    assert_eq!(paused.task.unwrap().control, TaskControl::Paused);
    let detail = lab.detail(task).await;
    assert_eq!(
        (detail.task.display, detail.task.paused_by),
        (DisplayState::Paused, Some(LedgerActor::Owner))
    );
    let k = &detail.continuations[0];
    assert_eq!(
        (k.state, k.hold),
        (ContinuationState::Held, Some(ContinuationHold::Paused))
    );
    // The agent can neither lift nor weaken an owner pause by itself.
    assert_eq!(
        lab.agent("r1", control(task, TaskControlOp::Resume, None))
            .await,
        Err(ResourceError::Conflict("ledger_owner_paused"))
    );
    let again = lab
        .agent("p2", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert_eq!(
        (again.applied, again.note.as_deref()),
        (false, Some("already_paused"))
    );
    // Relaying needs the owner's own message that this very turn serves:
    // one still queued, an older one, or a member's message is refused.
    let first_input = lab.input;
    let said = lab
        .message("o1", "please continue", Some(InputAuthor::Owner))
        .await;
    let relay = |id: &str, message| {
        (
            id.to_string(),
            control(task, TaskControlOp::Resume, Some(message)),
        )
    };
    let (id, command) = relay("r2", said);
    assert_eq!(
        lab.agent(&id, command).await,
        Err(ResourceError::Conflict("ledger_source_not_current"))
    );
    lab.next_turn("turn-2").await;
    assert_eq!(lab.input, said);
    let (id, command) = relay("r2b", first_input);
    assert_eq!(
        lab.agent(&id, command).await,
        Err(ResourceError::Conflict("ledger_source_not_current"))
    );
    let member = lab
        .message("m1", "please continue", Some(InputAuthor::Member))
        .await;
    let (id, command) = relay("r2c", member);
    assert_eq!(
        lab.agent(&id, command).await,
        Err(ResourceError::Conflict("ledger_source_not_owner"))
    );
    // Old owner messages cannot cancel or reopen either.
    let cancel = control(task, TaskControlOp::Cancel, Some(first_input));
    assert_eq!(
        lab.agent("x-old", cancel).await,
        Err(ResourceError::Conflict("ledger_source_not_current"))
    );
    let resumed = lab
        .agent("r3", control(task, TaskControlOp::Resume, Some(said)))
        .await
        .unwrap();
    assert!(resumed.applied);
    let k = &lab.detail(task).await.continuations[0];
    assert_eq!(
        (k.state, k.hold, k.run_id),
        (ContinuationState::Carried, None, Some(lab.run))
    );
    // The agent pauses and resumes its own work; an owner pause takes over.
    let own = lab
        .agent("p3", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(own.applied);
    assert_eq!(
        lab.detail(task).await.task.paused_by,
        Some(LedgerActor::Agent)
    );
    assert!(
        lab.owner("p4", control(task, TaskControlOp::Pause, None))
            .await
            .unwrap()
            .applied
    );
    assert_eq!(
        lab.detail(task).await.task.paused_by,
        Some(LedgerActor::Owner)
    );
    assert_eq!(
        lab.agent("r4", control(task, TaskControlOp::Resume, None))
            .await,
        Err(ResourceError::Conflict("ledger_owner_paused"))
    );
    // An answer while paused holds its continuation; a web resume releases
    // it and queues the owner's input for it.
    let r2 = lab.open("ask-2", ask("vat", Some(task))).await;
    let held = lab
        .owner("w2", respond(r2.id, 1, text("DE000000000")))
        .await
        .unwrap();
    let held = held.continuation.unwrap();
    assert_eq!(
        (held.state, held.hold),
        (ContinuationState::Held, Some(ContinuationHold::Paused))
    );
    assert!(
        lab.owner("r5", control(task, TaskControlOp::Resume, None))
            .await
            .unwrap()
            .applied
    );
    let detail = lab.detail(task).await;
    let released = detail
        .continuations
        .iter()
        .find(|k| k.id == held.id)
        .unwrap();
    assert_eq!(
        (released.state, released.hold),
        (ContinuationState::Queued, None)
    );
    assert!(released.message_id.is_some());
    assert_eq!(detail.task.control, TaskControl::Enabled);
    let idle = lab
        .owner("r6", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert_eq!(
        (idle.applied, idle.note.as_deref()),
        (false, Some("not_paused"))
    );
    let agent_pause = lab
        .agent("p5", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(agent_pause.applied);
    assert!(
        lab.agent("r7", control(task, TaskControlOp::Resume, None))
            .await
            .unwrap()
            .applied
    );
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT event FROM ledger_events WHERE entity='continuation' ORDER BY sequence",
    )
    .fetch_all(&lab.store().pool)
    .await
    .unwrap();
    assert!(events.contains(&"continuation.held".to_string()));
    assert!(events.contains(&"continuation.carried".to_string()));
    assert!(events.contains(&"continuation.released".to_string()));
    lab.finish().await;
}

#[tokio::test]
async fn cancel_cascades_and_an_old_reply_stays_stale() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let owned = lab.task("owner-task").await;
    sqlx::query("UPDATE ledger_tasks SET created_by='owner' WHERE id=?")
        .bind(owned.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        lab.agent("x0", control(owned, TaskControlOp::Cancel, None))
            .await,
        Err(ResourceError::Conflict("ledger_owner_task"))
    );
    let r1 = lab.open("ask-1", ask("address", Some(task))).await;
    lab.owner("w1", respond(r1.id, 1, text("Main street 1")))
        .await
        .unwrap();
    let r2 = lab.open("ask-2", ask("vat", Some(task))).await;
    let cancelled = lab
        .owner("x1", control(task, TaskControlOp::Cancel, None))
        .await
        .unwrap();
    assert!(cancelled.applied);
    assert_eq!(cancelled.task.unwrap().lifecycle, TaskLifecycle::Cancelled);
    let detail = lab.detail(task).await;
    let state = |id| detail.requests.iter().find(|r| r.id == id).unwrap().state;
    assert_eq!(
        (state(r1.id), state(r2.id)),
        (RequestState::Satisfied, RequestState::Cancelled)
    );
    assert_eq!(detail.continuations[0].state, ContinuationState::Cancelled);
    assert_eq!(detail.task.display, DisplayState::Cancelled);
    // An old reply after the cancel is kept, stale, and changes nothing.
    let late = lab
        .owner("w2", respond(r2.id, 1, text("DE000000000")))
        .await
        .unwrap();
    assert!(!late.applied && late.continuation.is_none());
    assert_eq!(late.response.unwrap().validation, ResponseValidation::Stale);
    assert_eq!(late.note.as_deref(), Some("request_cancelled"));
    assert_eq!(late.task.unwrap().lifecycle, TaskLifecycle::Cancelled);
    let twice = lab
        .owner("x2", control(task, TaskControlOp::Cancel, None))
        .await
        .unwrap();
    assert_eq!(
        (twice.applied, twice.note.as_deref()),
        (false, Some("already_cancelled"))
    );
    // Nothing new is opened on, or recorded against, the closed task.
    assert_eq!(
        lab.agent(
            "ask-3",
            LedgerCommand::RequestOpen(ask("colour", Some(task)))
        )
        .await,
        Err(ResourceError::Conflict("ledger_task_closed"))
    );
    let checkpoint = TaskCheckpoint {
        task_id: task,
        expected_revision: None,
        checkpoint: "late".into(),
        next_step: None,
    };
    assert_eq!(
        lab.agent("cp", LedgerCommand::TaskCheckpoint(checkpoint))
            .await,
        Err(ResourceError::Conflict("ledger_task_closed"))
    );
    assert_eq!(lab.detail(task).await.continuations.len(), 1);
    // The agent may cancel a task it created.
    let other = lab.task("scratch").await;
    assert!(
        lab.agent("x3", control(other, TaskControlOp::Cancel, None))
            .await
            .unwrap()
            .applied
    );
    lab.finish().await;
}
