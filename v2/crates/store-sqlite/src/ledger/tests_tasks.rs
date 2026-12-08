//! Tasks: independence within one thread, command idempotency, completion
//! with evidence, and the owner and agent read models.
use super::tests_fixture::*;
use super::*;

fn filter(c: &ConversationId, include_closed: bool) -> LedgerTaskFilter {
    LedgerTaskFilter {
        conversation: Some(c.clone()),
        include_closed,
        limit: 10,
    }
}

#[tokio::test]
async fn several_tasks_in_one_thread_stay_independent() {
    let lab = Lab::new().await;
    let (token, owner) = (lab.case.token(), lab.case.owner());
    let a = lab.task("alpha").await;
    let b = lab.task("beta").await;
    let r = lab.open("ask-a", ask("address", Some(a))).await;
    assert_eq!(
        (r.short_ref.as_str(), r.revision, r.state),
        ("R-1", 1, RequestState::Open)
    );
    // Task b keeps working while task a needs the owner.
    let checkpoint = TaskCheckpoint {
        task_id: b,
        expected_revision: Some(1),
        checkpoint: "Drafted section one".into(),
        next_step: Some("Draft section two".into()),
    };
    let receipt = lab
        .agent("cp-b", LedgerCommand::TaskCheckpoint(checkpoint.clone()))
        .await
        .unwrap();
    assert!(receipt.applied);
    assert_eq!(receipt.task.as_ref().unwrap().revision, 2);
    // A checkpoint against an old revision is refused.
    assert_eq!(
        lab.agent("cp-b-old", LedgerCommand::TaskCheckpoint(checkpoint))
            .await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    );
    let tasks = lab
        .store()
        .ledger_tasks(token, owner, &filter(&lab.c, false))
        .await
        .unwrap();
    let display = |id: LedgerTaskId| tasks.iter().find(|t| t.id == id).unwrap().display;
    assert_eq!(display(a), DisplayState::NeedsYou);
    assert_eq!(display(b), DisplayState::Working);
    assert_eq!(tasks.iter().find(|t| t.id == a).unwrap().short_ref, "T-1");
    let overview = lab.store().ledger_overview(token, owner).await.unwrap();
    assert_eq!(overview.needs_you.len(), 1);
    let item = &overview.needs_you[0];
    assert_eq!(item.request.id, r.id);
    assert_eq!(item.task_short_ref.as_deref(), Some("T-1"));
    assert_eq!(item.conversation_title.as_deref(), Some("Ledger"));
    let count = |state| {
        overview
            .tasks_by_state
            .iter()
            .find(|(s, _)| *s == state)
            .unwrap()
            .1
    };
    assert_eq!(
        (count(DisplayState::NeedsYou), count(DisplayState::Working)),
        (1, 1)
    );
    assert_eq!(
        (overview.open_requests, overview.enrolled_conversations),
        (1, 1)
    );
    assert_eq!(
        overview.snapshot_sequence,
        lab.count("SELECT max(sequence) FROM ledger_events").await
    );
    // The answer continues task a only.
    let answered = lab
        .owner("w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    assert!(answered.applied);
    let continuation = answered.continuation.unwrap();
    // The web answer queued the owner's input with its window intent.
    assert_eq!(continuation.state, ContinuationState::Queued);
    assert!(continuation.message_id.is_some());
    assert!(lab.detail(b).await.continuations.is_empty());
    let detail = lab.detail(a).await;
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(
        detail.continuations[0].dedupe_key,
        format!("task:{a}:epoch:1")
    );
    assert_eq!(
        detail.continuations[0].purpose,
        ContinuationPurpose::ContinueTaskStep
    );
    assert_eq!(
        detail.requests[0].answer.as_ref().unwrap().value,
        text("Main street 1")
    );
    // The agent sees both open tasks and the request answered within 24 h.
    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    assert!(snapshot.enrolled);
    assert_eq!(snapshot.tasks.len(), 2);
    assert_eq!(snapshot.requests.len(), 1);
    assert_eq!(snapshot.requests[0].state, RequestState::Satisfied);
    assert!(snapshot.requests[0].answer.is_some());
    // Unresolved requests come first, newest first, then resolved ones.
    let older = lab.open("ask-b1", ask("vat", Some(b))).await;
    let newer = lab.open("ask-b2", ask("iban", Some(b))).await;
    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let order: Vec<_> = snapshot.requests.iter().map(|r| r.id).collect();
    assert_eq!(order, [newer.id, older.id, r.id]);
    // Events of the owner, in order, from a cursor.
    let events = lab
        .store()
        .ledger_events_after(token, owner, 0, 200)
        .await
        .unwrap();
    assert!(events.windows(2).all(|w| w[0].sequence < w[1].sequence));
    assert_eq!(events[0].event, "task.created");
    assert_eq!(
        lab.store().ledger_events_after(token, owner, 0, 0).await,
        Err(ResourceError::Invalid)
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_command_id_replays_its_receipt_and_refuses_another_payload() {
    let lab = Lab::new().await;
    let first = lab
        .agent("same-id", LedgerCommand::TaskCreate(create("alpha")))
        .await
        .unwrap();
    assert!(first.applied && !first.duplicate);
    let again = lab
        .agent("same-id", LedgerCommand::TaskCreate(create("alpha")))
        .await
        .unwrap();
    assert!(again.duplicate);
    assert_eq!(
        LedgerReceipt {
            duplicate: false,
            ..again
        },
        first
    );
    assert_eq!(
        lab.agent("same-id", LedgerCommand::TaskCreate(create("other")))
            .await,
        Err(ResourceError::Conflict("ledger_command_conflict"))
    );
    // Another command id: the same key and content is the same task.
    let unchanged = lab
        .agent("second-id", LedgerCommand::TaskCreate(create("alpha")))
        .await
        .unwrap();
    assert!(!unchanged.applied && !unchanged.duplicate);
    assert_eq!(unchanged.note.as_deref(), Some("unchanged"));
    assert_eq!(unchanged.task.unwrap().id, first.task.as_ref().unwrap().id);
    let mut renamed = create("alpha");
    renamed.title = "Renamed".into();
    assert_eq!(
        lab.agent("third-id", LedgerCommand::TaskCreate(renamed))
            .await,
        Err(ResourceError::Conflict("ledger_task_key_conflict"))
    );
    // The lifecycle is part of the content: a planned repeat of an active
    // task is another task.
    let planned = TaskCreate {
        lifecycle: Some(TaskLifecycle::Planned),
        ..create("alpha")
    };
    assert_eq!(
        lab.agent("fourth-id", LedgerCommand::TaskCreate(planned))
            .await,
        Err(ResourceError::Conflict("ledger_task_key_conflict"))
    );
    // Command ids are per scope: the owner's "same-id" is its own command.
    let task = first.task.unwrap().id;
    let paused = lab
        .owner("same-id", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(paused.applied && !paused.duplicate);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_command_receipts")
            .await,
        3
    );
    // A refused command stores nothing.
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_command_receipts WHERE command_id='third-id'")
            .await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn completion_needs_no_open_blocker_stores_evidence_and_links_the_run() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let blocker = lab.open("ask-1", ask("address", Some(task))).await;
    let side = lab
        .open(
            "ask-2",
            RequestOpen {
                blocking: false,
                ..ask("colour", Some(task))
            },
        )
        .await;
    assert_eq!(
        lab.agent("done-1", complete(task)).await,
        Err(ResourceError::Conflict("ledger_open_requests"))
    );
    lab.owner("w1", respond(blocker.id, 1, text("Main street 1")))
        .await
        .unwrap();
    let done = lab.agent("done-2", complete(task)).await.unwrap();
    assert!(done.applied);
    // The owner's queued answer input stays: an agent never retires it.
    assert_eq!(done.note.as_deref(), Some("already_queued"));
    assert_eq!(
        done.task.as_ref().unwrap().lifecycle,
        TaskLifecycle::Completed
    );
    let detail = lab.detail(task).await;
    let completion = detail.task.completion.clone().unwrap();
    assert_eq!(completion.reported_by, LedgerActor::Agent);
    assert_eq!(completion.run_id, Some(lab.run));
    assert_eq!(completion.evidence[0].reference, "reports/synthetic.pdf");
    assert_eq!(detail.task.display, DisplayState::Completed);
    assert_eq!(detail.runs.len(), 1);
    // The dispatched turn, as observed (the fixture's turn has not reported
    // its start yet).
    assert_eq!(detail.runs[0].run_id, lab.run);
    assert!(matches!(
        detail.runs[0].run_state.as_deref(),
        Some("starting" | "running")
    ));
    // The unanswered non-blocking request closes with the task; the
    // answer's continuation keeps its queued owner input (the observer
    // follows its run, which sees the task completed).
    assert!(detail
        .continuations
        .iter()
        .all(|k| k.state == ContinuationState::Queued));
    let side = detail.requests.iter().find(|r| r.id == side.id).unwrap();
    assert_eq!(side.state, RequestState::Cancelled);
    assert_eq!(
        lab.agent("done-3", complete(task)).await,
        Err(ResourceError::Conflict("ledger_task_closed"))
    );
    // Only the owner (or the agent relaying the owner) reopens.
    assert_eq!(
        lab.agent("reopen-agent", control(task, TaskControlOp::Reopen, None))
            .await,
        Err(ResourceError::Conflict("ledger_source_not_owner"))
    );
    let reopened = lab
        .owner("reopen", control(task, TaskControlOp::Reopen, None))
        .await
        .unwrap();
    assert!(reopened.applied);
    let detail = lab.detail(task).await;
    assert_eq!(
        (detail.task.lifecycle, detail.task.completion.is_none()),
        (TaskLifecycle::Active, true)
    );
    let again = lab
        .owner("reopen-2", control(task, TaskControlOp::Reopen, None))
        .await
        .unwrap();
    assert_eq!(
        (again.applied, again.note.as_deref()),
        (false, Some("not_closed"))
    );
    // The owner may close with evidence too.
    let owner_done = lab.owner("owner-done", complete(task)).await.unwrap();
    assert!(owner_done.applied);
    let completion = lab.detail(task).await.task.completion.unwrap();
    assert_eq!(
        (completion.reported_by, completion.run_id),
        (LedgerActor::Owner, None)
    );
    lab.finish().await;
}

#[test]
fn display_state_follows_the_documented_order() {
    use super::rows::display;
    use DisplayState as D;
    use TaskControl::{Enabled, Paused};
    use TaskLifecycle::{Active, Cancelled, Completed, Planned};
    assert_eq!(
        display(Completed, Paused, 2, true, Some("running"), true),
        D::Completed
    );
    assert_eq!(
        display(Cancelled, Enabled, 1, false, None, false),
        D::Cancelled
    );
    assert_eq!(
        display(Active, Paused, 1, true, Some("running"), true),
        D::Paused
    );
    assert_eq!(
        display(Active, Enabled, 1, true, Some("failed"), true),
        D::NeedsYou
    );
    assert_eq!(
        display(Active, Enabled, 0, true, Some("running"), true),
        D::NeedsRecovery
    );
    assert_eq!(
        display(Active, Enabled, 0, false, Some("failed"), true),
        D::NeedsRecovery
    );
    assert_eq!(
        display(Active, Enabled, 0, false, Some("blocked"), true),
        D::NeedsRecovery
    );
    assert_eq!(
        display(Active, Enabled, 0, false, Some("starting"), true),
        D::Working
    );
    assert_eq!(
        display(Planned, Enabled, 0, false, Some("succeeded"), true),
        D::Queued
    );
    assert_eq!(display(Planned, Enabled, 0, false, None, false), D::Planned);
    assert_eq!(
        display(Active, Enabled, 0, false, Some("succeeded"), false),
        D::Waiting
    );
}
